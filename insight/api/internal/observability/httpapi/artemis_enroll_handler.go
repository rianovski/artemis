package httpapi

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"strings"
	"sync"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// ArtemisEnrollRoutes need no session: a token or a current certificate is the
// credential. The edge publishes them at /agent/enroll, /agent/renew and
// /agent/control; /agent/revoked is what the edge itself reads.
var ArtemisEnrollRoutes = []string{"/api/public/artemis/enroll", "/api/public/artemis/renew", "/api/public/artemis/control", "/api/public/artemis/revoked", "/api/public/artemis/hub-control"}

// ArtemisEnrollment is artemis.Enrollment.
type ArtemisEnrollment interface {
	EnrollAs(ctx context.Context, token, cluster, host, csr, from string) (artemis.EnrollIssued, error)
	Renew(ctx context.Context, certificate, csr, from string) (artemis.EnrollIssued, error)
	Control(ctx context.Context, certificate, payload, signature string) (artemis.AgentControlAnswer, error)
	RevokedAgentSerials(ctx context.Context) ([]string, error)
}

const (
	artemisEnrollPerMinute = 60
	// Every installed cluster asks twice a minute: its controller, and its
	// cluster component for the managed databases (agent 0.18.1).
	artemisControlPerMinute = 1200
	artemisEnrollRefusal    = "enrollment refused: the token or certificate is not valid for this request"
)

// artemisWindow counts requests per minute.
type artemisWindow struct {
	mu     sync.Mutex
	window time.Time
	count  int
	limit  int
}

func (l *artemisWindow) allow(now time.Time) bool {
	l.mu.Lock()
	defer l.mu.Unlock()
	if now.Sub(l.window) >= time.Minute {
		l.window, l.count = now, 0
	}
	l.count++
	return l.count <= l.limit
}

// undo takes back a request that turned out not to be an agent's. These
// routes are open to the internet, so junk must not use up what the
// installed agents need.
func (l *artemisWindow) undo() {
	l.mu.Lock()
	defer l.mu.Unlock()
	l.count = max(0, l.count-1)
}

// ArtemisEnrollHandler answers enrolling agents. Every refusal reads the same.
type ArtemisEnrollHandler struct {
	enrollment ArtemisEnrollment
	enroll     artemisWindow
	control    artemisWindow
	hubControl ArtemisHubControl
	hubKey     string
}

func NewArtemisEnrollHandler(enrollment ArtemisEnrollment) *ArtemisEnrollHandler {
	return &ArtemisEnrollHandler{enrollment: enrollment, enroll: artemisWindow{limit: artemisEnrollPerMinute},
		control: artemisWindow{limit: artemisControlPerMinute}}
}

func (h *ArtemisEnrollHandler) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	if strings.HasSuffix(r.URL.Path, "/revoked") {
		h.revoked(w, r)
		return
	}
	if r.Method != http.MethodPost {
		writeMethodNotAllowed(w, "POST, OPTIONS")
		return
	}
	if strings.HasSuffix(r.URL.Path, "/hub-control") {
		h.hubControlAnswer(w, r)
		return
	}
	if strings.HasSuffix(r.URL.Path, "/control") {
		h.controlAnswer(w, r)
		return
	}
	if !h.enroll.allow(time.Now()) {
		writeJSONError(w, http.StatusTooManyRequests, "too many requests")
		return
	}
	var request struct {
		Token       string `json:"token"`
		Cluster     string `json:"cluster"`
		Host        string `json:"host"`
		CSR         string `json:"csr"`
		Certificate string `json:"certificate"`
	}
	if err := json.NewDecoder(io.LimitReader(r.Body, 64<<10)).Decode(&request); err != nil {
		h.enroll.undo()
		writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
		return
	}
	from := strings.TrimSpace(strings.Split(r.Header.Get("X-Forwarded-For"), ",")[0])
	var issued artemis.EnrollIssued
	var err error
	if strings.HasSuffix(r.URL.Path, "/renew") {
		issued, err = h.enrollment.Renew(r.Context(), request.Certificate, request.CSR, from)
	} else {
		issued, err = h.enrollment.EnrollAs(r.Context(), request.Token, request.Cluster, request.Host, request.CSR, from)
	}
	switch {
	case err == nil:
		writeJSON(w, r, http.StatusOK, issued)
	case errors.Is(err, artemis.ErrEnrollRefused):
		h.enroll.undo()
		slog.Default().WarnContext(r.Context(), "artemis enrollment refused", slog.String("cluster", request.Cluster), slog.String("from", from))
		writeJSONError(w, http.StatusForbidden, artemisEnrollRefusal)
	default:
		slog.Default().ErrorContext(r.Context(), "artemis enrollment failed", slog.String("cause", err.Error()))
		writeJSONError(w, http.StatusServiceUnavailable, "enrollment is unavailable")
	}
}

// controlAnswer tells a cluster's controller what its agents should do.
func (h *ArtemisEnrollHandler) controlAnswer(w http.ResponseWriter, r *http.Request) {
	if !h.control.allow(time.Now()) {
		writeJSONError(w, http.StatusTooManyRequests, "too many requests")
		return
	}
	var request struct {
		Certificate string `json:"certificate"`
		Payload     string `json:"payload"`
		Signature   string `json:"signature"`
	}
	if err := json.NewDecoder(io.LimitReader(r.Body, 256<<10)).Decode(&request); err != nil {
		h.control.undo()
		writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
		return
	}
	answer, err := h.enrollment.Control(r.Context(), request.Certificate, request.Payload, request.Signature)
	switch {
	case err == nil:
		writeJSON(w, r, http.StatusOK, answer)
	case errors.Is(err, artemis.ErrEnrollRefused):
		h.control.undo()
		writeJSONError(w, http.StatusForbidden, artemisEnrollRefusal)
	default:
		slog.Default().ErrorContext(r.Context(), "artemis sensor control failed", slog.String("cause", err.Error()))
		writeJSONError(w, http.StatusServiceUnavailable, "agent control is unavailable")
	}
}

// revoked lists, one per line, the serials of certificates the edge refuses
// (nginx $ssl_client_serial). A serial says nothing about a cluster by itself.
func (h *ArtemisEnrollHandler) revoked(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodGet {
		writeMethodNotAllowed(w, "GET, OPTIONS")
		return
	}
	serials, err := h.enrollment.RevokedAgentSerials(r.Context())
	if err != nil {
		slog.Default().ErrorContext(r.Context(), "artemis revoked serials failed", slog.String("cause", err.Error()))
		writeJSONError(w, http.StatusServiceUnavailable, "the list is unavailable")
		return
	}
	w.Header().Set("Content-Type", "text/plain; charset=utf-8")
	w.WriteHeader(http.StatusOK)
	for _, serial := range serials {
		_, _ = io.WriteString(w, serial+"\n")
	}
}

// ObservabilityEnrollTokens keeps the tokens; artemis.SQLAdapter.
type ObservabilityEnrollTokens interface {
	CreateEnrollTokenKind(ctx context.Context, cluster, by string, validityDays int, kind string) (string, artemis.EnrollToken, error)
	EnrollTokens(ctx context.Context) ([]artemis.EnrollToken, error)
	RevokeEnrollToken(ctx context.Context, id int64, by string) error
}

// WithEnrollTokens adds the administrators' token list.
func (h *ObservabilityHandler) WithEnrollTokens(store ObservabilityEnrollTokens) *ObservabilityHandler {
	h.enrollTokens = store
	return h
}

func (h *ObservabilityHandler) enrollmentTokens(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if !caller.admin {
		writeJSONError(w, http.StatusForbidden, "Only administrators manage agent tokens")
		return
	}
	if h.enrollTokens == nil {
		writeJSONError(w, http.StatusServiceUnavailable, "Agent tokens are unavailable")
		return
	}
	switch r.Method {
	case http.MethodGet:
		tokens, err := h.enrollTokens.EnrollTokens(r.Context())
		if err != nil {
			h.logFailure(r, "enroll tokens", err)
			writeJSONError(w, http.StatusInternalServerError, "Agent tokens could not be read")
			return
		}
		writeJSON(w, r, http.StatusOK, map[string]any{"tokens": tokens})
	case http.MethodPost:
		var request struct {
			Cluster      string `json:"cluster"`
			ValidityDays int    `json:"validity_days"`
			Kind         string `json:"kind"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 4<<10)).Decode(&request); err != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		token, created, err := h.enrollTokens.CreateEnrollTokenKind(r.Context(), request.Cluster, caller.username, request.ValidityDays, request.Kind)
		if errors.Is(err, artemis.ErrInvalidEnrollKind) {
			writeJSONError(w, http.StatusBadRequest, "Token kind must be cluster or hosts")
			return
		}
		if errors.Is(err, artemis.ErrInvalidEnrollValidity) {
			writeJSONError(w, http.StatusBadRequest, "Certificate validity must be 90, 180 or 365 days")
			return
		}
		if errors.Is(err, artemis.ErrInvalidEnrollCluster) {
			writeJSONError(w, http.StatusBadRequest, "Nama cluster hanya boleh huruf kecil, angka dan tanda hubung")
			return
		}
		if err != nil {
			h.logFailure(r, "enroll token", err)
			writeJSONError(w, http.StatusInternalServerError, "Agent token could not be created")
			return
		}
		writeJSON(w, r, http.StatusCreated, map[string]any{"token": token, "item": created})
	case http.MethodDelete:
		var request struct {
			ID int64 `json:"id"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 4<<10)).Decode(&request); err != nil || request.ID <= 0 {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		if err := h.enrollTokens.RevokeEnrollToken(r.Context(), request.ID, caller.username); err != nil {
			h.logFailure(r, "revoke enroll token", err)
			writeJSONError(w, http.StatusInternalServerError, "Agent token could not be revoked")
			return
		}
		w.WriteHeader(http.StatusNoContent)
	default:
		writeMethodNotAllowed(w, "GET, POST, DELETE, OPTIONS")
	}
}

// clusterNamespaceReader is artemis.Service.ClusterNamespaces.
type clusterNamespaceReader interface {
	ClusterNamespaces(ctx context.Context) (map[string][]artemis.ReportedNamespace, error)
}

// addSeenNamespaces fills in the namespaces each cluster's agents see, from
// the metrics, where the controller did not report them itself. A failed read
// only leaves the lists as they were.
func (h *ObservabilityHandler) addSeenNamespaces(r *http.Request, clusters []artemis.AgentCluster) {
	reader, ok := h.metrics.(clusterNamespaceReader)
	if !ok {
		return
	}
	seen, err := reader.ClusterNamespaces(r.Context())
	if err != nil {
		h.logFailure(r, "cluster namespaces", err)
		return
	}
	for i := range clusters {
		if list := seen[clusters[i].Cluster]; len(clusters[i].SeenNamespaces) == 0 && len(list) > 0 {
			clusters[i].SeenNamespaces = list
		}
	}
}

// ObservabilityAgentControl keeps what each cluster's agents should do; artemis.SQLAdapter.
type ObservabilityAgentControl interface {
	AgentClusters(ctx context.Context) ([]artemis.AgentCluster, error)
	SetAgentCluster(ctx context.Context, cluster, action, by string, release *artemis.AgentRelease) error
	SetAgentNamespaces(ctx context.Context, cluster, mode string, namespaces []string, by string) (artemis.NamespacePolicy, error)
	SetHostApm(ctx context.Context, cluster, target string, choice artemis.HostApmChoice, by string) (map[string]artemis.HostApmChoice, error)
	SetAgentApm(ctx context.Context, cluster string, namespaces []string, overrides map[string]string, by string) (artemis.ApmPolicy, error)
	RestartApmWorkloads(ctx context.Context, cluster string, workloads []artemis.ApmRestart, by string) (int, error)
	ForgetAgentHost(ctx context.Context, cluster, host, by string) error
}

// HostPackages finds and streams host packages (phase 18).
type HostPackages interface {
	artemis.HostReleases
	OpenPackage(ctx context.Context, p artemis.HostPackage) (io.ReadCloser, error)
}

// WithHostPackages adds the host package list and download.
func (h *ObservabilityHandler) WithHostPackages(packages HostPackages) *ObservabilityHandler {
	h.hostPackages = packages
	return h
}

// agentPackage downloads the newest host package for an OS (an
// administrator copies it to hosts that cannot reach the registry).
func (h *ObservabilityHandler) agentPackage(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if !caller.admin {
		writeJSONError(w, http.StatusForbidden, "Only administrators manage agents")
		return
	}
	if r.Method != http.MethodGet {
		writeMethodNotAllowed(w, "GET, OPTIONS")
		return
	}
	if h.hostPackages == nil {
		writeJSONError(w, http.StatusServiceUnavailable, "Host packages are unavailable")
		return
	}
	osName := r.URL.Query().Get("os")
	if osName != "linux" && osName != "windows" {
		writeJSONError(w, http.StatusBadRequest, "os must be linux or windows")
		return
	}
	version := r.URL.Query().Get("version")
	if version == "" {
		latest, err := h.hostPackages.Latest(r.Context())
		if err != nil {
			h.logFailure(r, "host release", err)
			writeJSONError(w, http.StatusServiceUnavailable, "No host package is published yet")
			return
		}
		version = latest.Version
	}
	if !artemis.IsAgentRelease(version) {
		writeJSONError(w, http.StatusBadRequest, "version must be a release (vX.Y.Z)")
		return
	}
	pkg, err := h.hostPackages.Package(r.Context(), version, osName)
	if err != nil {
		h.logFailure(r, "host package", err)
		writeJSONError(w, http.StatusNotFound, "That package is not published")
		return
	}
	body, err := h.hostPackages.OpenPackage(r.Context(), pkg)
	if err != nil {
		h.logFailure(r, "host package download", err)
		writeJSONError(w, http.StatusBadGateway, "The package could not be read from the registry")
		return
	}
	defer body.Close()
	w.Header().Set("Content-Type", "application/gzip")
	w.Header().Set("Content-Disposition", fmt.Sprintf("attachment; filename=\"artemis-sensor-%s-%s.tar.gz\"", osName, version))
	w.Header().Set("X-Content-SHA256", strings.TrimPrefix(pkg.Digest, "sha256:"))
	if pkg.Size > 0 {
		w.Header().Set("Content-Length", fmt.Sprint(pkg.Size))
	}
	w.WriteHeader(http.StatusOK)
	_, _ = io.Copy(w, body)
}

// WithAgentControl adds Manage Observability's cluster actions.
func (h *ObservabilityHandler) WithAgentControl(store ObservabilityAgentControl, releases artemis.AgentReleases) *ObservabilityHandler {
	h.agentControl, h.releases = store, releases
	return h
}

func (h *ObservabilityHandler) agentClusters(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if !caller.admin {
		writeJSONError(w, http.StatusForbidden, "Only administrators manage agents")
		return
	}
	if h.agentControl == nil {
		// Not the control plane here (another instance is): the admin page asks
		// this route to find out. A 503 on every Manage Observability load
		// read as a failure in the browser console; GET answers plainly.
		if r.Method == http.MethodGet {
			writeJSON(w, r, http.StatusOK, map[string]any{"clusters": []artemis.AgentCluster{}, "latest": nil, "poll_seconds": 0, "control_plane": false})
			return
		}
		writeJSONError(w, http.StatusServiceUnavailable, "Agent management is unavailable")
		return
	}
	var latest *artemis.AgentRelease
	if h.releases != nil {
		if release, err := h.releases.Latest(r.Context()); err == nil {
			latest = &release
		} else {
			h.logFailure(r, "agent release", err)
		}
	}
	switch r.Method {
	case http.MethodGet:
		clusters, err := h.agentControl.AgentClusters(r.Context())
		if err != nil {
			h.logFailure(r, "agent clusters", err)
			writeJSONError(w, http.StatusInternalServerError, "Agents could not be read")
			return
		}
		h.addSeenNamespaces(r, clusters)
		var hostLatest *artemis.AgentRelease
		if h.hostPackages != nil {
			if release, err := h.hostPackages.Latest(r.Context()); err == nil {
				hostLatest = &release
			}
		}
		writeJSON(w, r, http.StatusOK, map[string]any{"clusters": clusters, "latest": latest, "host_latest": hostLatest, "poll_seconds": artemis.AgentControlPoll})
	case http.MethodDelete:
		// Forget one host of a group (taken out of service).
		cluster, host := r.URL.Query().Get("cluster"), r.URL.Query().Get("host")
		err := h.agentControl.ForgetAgentHost(r.Context(), cluster, host, caller.username)
		switch {
		case err == nil:
			w.WriteHeader(http.StatusNoContent)
		case errors.Is(err, artemis.ErrUnknownHost):
			writeJSONError(w, http.StatusNotFound, "No such host in this group")
		case errors.Is(err, artemis.ErrInvalidEnrollCluster):
			writeJSONError(w, http.StatusBadRequest, "Invalid group or host name")
		default:
			h.logFailure(r, "forget host", err)
			writeJSONError(w, http.StatusInternalServerError, "The host could not be removed from the list")
		}
	case http.MethodPost:
		var request struct {
			Cluster string `json:"cluster"`
			Action  string `json:"action"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 4<<10)).Decode(&request); err != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		err := h.agentControl.SetAgentCluster(r.Context(), request.Cluster, request.Action, caller.username, latest)
		switch {
		case err == nil:
			w.WriteHeader(http.StatusNoContent)
		case errors.Is(err, artemis.ErrInvalidEnrollCluster), errors.Is(err, artemis.ErrInvalidAgentAction):
			writeJSONError(w, http.StatusBadRequest, "That action is not possible for this cluster")
		case errors.Is(err, artemis.ErrNoAgentRelease):
			writeJSONError(w, http.StatusConflict, "No newer agent version is available right now")
		default:
			h.logFailure(r, "agent action", err)
			writeJSONError(w, http.StatusInternalServerError, "The action could not be saved")
		}
	case http.MethodPut:
		// The namespaces a cluster's agents send data from.
		var request struct {
			Cluster    string   `json:"cluster"`
			Mode       string   `json:"mode"`
			Namespaces []string `json:"namespaces"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 64<<10)).Decode(&request); err != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		policy, err := h.agentControl.SetAgentNamespaces(r.Context(), request.Cluster, request.Mode, request.Namespaces, caller.username)
		switch {
		case err == nil:
			writeJSON(w, r, http.StatusOK, policy)
		case errors.Is(err, artemis.ErrInvalidNamespacePolicy):
			writeJSONError(w, http.StatusBadRequest, "Choose all namespaces, or at least one valid namespace name (at most 500)")
		case errors.Is(err, artemis.ErrInvalidEnrollCluster), errors.Is(err, artemis.ErrInvalidAgentAction):
			writeJSONError(w, http.StatusBadRequest, "Namespaces cannot be set for this cluster")
		default:
			h.logFailure(r, "agent namespaces", err)
			writeJSONError(w, http.StatusInternalServerError, "The namespaces could not be saved")
		}
	case http.MethodPatch:
		// APM for one application of a host group (IIS pool or systemd unit).
		var request struct {
			Cluster string `json:"cluster"`
			Target  string `json:"target"`
			On      bool   `json:"on"`
			Lang    string `json:"lang"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 4<<10)).Decode(&request); err != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		choices, err := h.agentControl.SetHostApm(r.Context(), request.Cluster, request.Target, artemis.HostApmChoice{On: request.On, Lang: request.Lang}, caller.username)
		switch {
		case err == nil:
			writeJSON(w, r, http.StatusOK, map[string]any{"host_apm": choices})
		case errors.Is(err, artemis.ErrInvalidHostApm):
			writeJSONError(w, http.StatusBadRequest, "That application name or language cannot be traced")
		case errors.Is(err, artemis.ErrInvalidEnrollCluster), errors.Is(err, artemis.ErrInvalidAgentAction):
			writeJSONError(w, http.StatusBadRequest, "APM cannot be set for this group")
		default:
			h.logFailure(r, "host apm", err)
			writeJSONError(w, http.StatusInternalServerError, "The APM choice could not be saved")
		}
	default:
		writeMethodNotAllowed(w, "GET, POST, PUT, PATCH, DELETE, OPTIONS")
	}
}

// agentApm is Manage Observability › Clusters › APM: GET a cluster's APM
// choice with what its controller reports and the languages its agents
// detected, PUT the choice (namespaces and per-workload overrides), POST a
// restart of one workload.
func (h *ObservabilityHandler) agentApm(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if !caller.admin {
		writeJSONError(w, http.StatusForbidden, "Only administrators manage agents")
		return
	}
	if h.agentControl == nil {
		writeJSONError(w, http.StatusServiceUnavailable, "Agent management is unavailable")
		return
	}
	switch r.Method {
	case http.MethodGet:
		cluster := r.URL.Query().Get("cluster")
		clusters, err := h.agentControl.AgentClusters(r.Context())
		if err != nil {
			h.logFailure(r, "agent apm", err)
			writeJSONError(w, http.StatusInternalServerError, "Agents could not be read")
			return
		}
		var found *artemis.AgentCluster
		for i := range clusters {
			if clusters[i].Cluster == cluster {
				found = &clusters[i]
			}
		}
		if found == nil {
			writeJSONError(w, http.StatusNotFound, "No such cluster")
			return
		}
		h.addSeenNamespaces(r, clusters)
		detected := []artemis.DetectedRuntime{}
		detectedRead := false
		if reader, ok := h.metrics.(artemis.ApmRuntimes); ok {
			if list, err := reader.WorkloadRuntimes(r.Context(), cluster); err == nil {
				detected, detectedRead = list, true
			} else {
				h.logFailure(r, "apm runtimes", err)
			}
		}
		writeJSON(w, r, http.StatusOK, map[string]any{
			"cluster": found.Cluster, "policy": found.ApmPolicy, "applied_revision": found.AppliedApmRevision,
			"webhook": found.ApmWebhook, "workloads": found.ApmWorkloads, "restart": found.ApmRestart,
			"restart_done": found.ApmRestartDone, "restart_queue": found.ApmRestartQueue, "restart_failures": found.ApmRestartFailures, "detected": detected, "detected_read": detectedRead,
			"namespaces": found.SeenNamespaces, "version": found.Version, "last_seen_at": found.LastSeenAt,
			"languages": artemis.ApmLanguages, "planned": artemis.ApmWorkloads(found.ApmPolicy, detected),
		})
	case http.MethodPut:
		var request struct {
			Cluster    string            `json:"cluster"`
			Namespaces []string          `json:"namespaces"`
			Overrides  map[string]string `json:"overrides"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 256<<10)).Decode(&request); err != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		policy, err := h.agentControl.SetAgentApm(r.Context(), request.Cluster, request.Namespaces, request.Overrides, caller.username)
		switch {
		case err == nil:
			writeJSON(w, r, http.StatusOK, policy)
		case errors.Is(err, artemis.ErrInvalidApmPolicy):
			writeJSONError(w, http.StatusBadRequest, "Use valid namespace and workload names and a known language")
		case errors.Is(err, artemis.ErrInvalidEnrollCluster), errors.Is(err, artemis.ErrInvalidAgentAction):
			writeJSONError(w, http.StatusBadRequest, "APM cannot be set for this cluster")
		default:
			h.logFailure(r, "agent apm", err)
			writeJSONError(w, http.StatusInternalServerError, "The APM choice could not be saved")
		}
	case http.MethodPost:
		// One workload, or several in "workloads" (restart all that wait).
		var request struct {
			Cluster   string               `json:"cluster"`
			Namespace string               `json:"namespace"`
			Kind      string               `json:"kind"`
			Name      string               `json:"name"`
			Workloads []artemis.ApmRestart `json:"workloads"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 128<<10)).Decode(&request); err != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		workloads := request.Workloads
		if len(workloads) == 0 {
			workloads = []artemis.ApmRestart{{Namespace: request.Namespace, Kind: request.Kind, Name: request.Name}}
		}
		queued, err := h.agentControl.RestartApmWorkloads(r.Context(), request.Cluster, workloads, caller.username)
		switch {
		case err == nil:
			writeJSON(w, r, http.StatusAccepted, map[string]int{"queued": queued})
		case errors.Is(err, artemis.ErrInvalidApmRestart), errors.Is(err, artemis.ErrInvalidEnrollCluster):
			writeJSONError(w, http.StatusBadRequest, "Only a Deployment, StatefulSet or DaemonSet of an APM namespace on a running cluster restarts")
		default:
			h.logFailure(r, "agent apm restart", err)
			writeJSONError(w, http.StatusInternalServerError, "The restart could not be requested")
		}
	default:
		writeMethodNotAllowed(w, "GET, PUT, POST, OPTIONS")
	}
}
