package artemis

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"regexp"
	"strings"
	"time"
)

// Host installs (phase 18): the agent on a Linux VM or a Windows Server, not
// in a cluster. Hosts are enrolled in groups: an administrator mints a
// "hosts" token for a group, and every host installed with it before it
// expires gets its own certificate for the group (each host makes its own
// key). The group is a row of observability_agent_clusters like a cluster
// (platform "hosts"), so pause, remove and auto-update work the same; each
// host is a row of observability_agent_hosts. The agent itself asks for its
// orders (component "host") and updates its own binary from the public host
// package repository, one image index with a linux and a windows image.
const (
	EnrollKindCluster = "cluster"
	EnrollKindHosts   = "hosts"
	HostComponent     = "host"
	// A hosts token is rolled out to many machines, often over days.
	enrollHostsTokenTTL = 7 * 24 * time.Hour
	// DefaultHostPackage is where host packages are published.
	DefaultHostPackage = "ghcr.io/rianovski/artemis-sensor-host"
	// HostPlatform marks a group of hosts in observability_agent_clusters.
	HostPlatform = "hosts"
)

var hostNamePattern = regexp.MustCompile(`^[a-z0-9]([-a-z0-9_.]{0,61}[a-z0-9])?$`)

// ErrUnknownHost is a host that is not in the group.
var ErrUnknownHost = errors.New("artemis: no such host")

// HostReport is what a host says about itself with each request.
type HostReport struct {
	Name      string   `json:"name"`
	OS        string   `json:"os"`
	OSVersion string   `json:"os_version"`
	Arch      string   `json:"arch"`
	Version   string   `json:"version"`
	Platform  string   `json:"platform"`
	Docker    bool     `json:"docker"`
	IIS       bool     `json:"iis"`
	IISSites  []string `json:"iis_sites,omitempty"`
	// Apm is what the host could trace; nil from agents before 0.19.11.
	Apm *[]HostApmTarget `json:"apm,omitempty"`
}

// AgentHost is one host of a group as Manage Observability shows it.
type AgentHost struct {
	Name      string   `json:"name"`
	OS        string   `json:"os"`
	OSVersion string   `json:"os_version"`
	Arch      string   `json:"arch"`
	Version   string   `json:"version"`
	Platform  string   `json:"platform"`
	Docker    bool     `json:"docker"`
	IIS       bool     `json:"iis"`
	IISSites  []string `json:"iis_sites"`
	// Apm is nil when the host's agent cannot be told what to trace.
	Apm        []HostApmTarget `json:"apm,omitempty"`
	State      string          `json:"state"`
	Message    string          `json:"message"`
	EnrolledAt *time.Time      `json:"enrolled_at"`
	LastSeenAt *time.Time      `json:"last_seen_at"`
}

// HostUpdate names the package a host should move to.
type HostUpdate struct {
	Version string `json:"version"`
	URL     string `json:"url"`
	SHA256  string `json:"sha256"`
	Size    int64  `json:"size"`
	// Signature is the release's signature on SHA256 (release_sign.go).
	Signature string `json:"signature,omitempty"`
}

// HostPackage is one platform's layer of a host release.
type HostPackage struct {
	Version string `json:"version"`
	OS      string `json:"os"`
	URL     string `json:"url"`
	Digest  string `json:"digest"`
	Size    int64  `json:"size"`
	// Signature is empty for a release made before releases were signed.
	Signature string `json:"-"`
}

// HostReleases finds host packages.
type HostReleases interface {
	Latest(ctx context.Context) (AgentRelease, error)
	Package(ctx context.Context, version, osName string) (HostPackage, error)
}

// WithHostReleases names the host packages hosts update to.
func (e *Enrollment) WithHostReleases(releases HostReleases) *Enrollment {
	e.hostReleases = releases
	return e
}

// WithHostPackageLinks names where a host downloads a package from, when it
// cannot read the registry itself (a private one).
func (e *Enrollment) WithHostPackageLinks(link func(version, osName string) string) *Enrollment {
	e.hostPackageLink = link
	return e
}

// Package is the layer of osName's image in release version (amd64).
func (r *RegistryReleases) Package(ctx context.Context, version, osName string) (HostPackage, error) {
	key := version + "/" + osName
	r.pkgMu.Lock()
	if p, ok := r.packages[key]; ok {
		r.pkgMu.Unlock()
		return p, nil
	}
	r.pkgMu.Unlock()
	host, path, ok := strings.Cut(r.repository, "/")
	if !ok || !IsAgentRelease(version) {
		return HostPackage{}, ErrNoAgentRelease
	}
	base := "https://" + host + "/v2/" + path
	body, token, err := r.get(ctx, base+"/manifests/"+version, "")
	if err != nil {
		return HostPackage{}, err
	}
	var index struct {
		Manifests []struct {
			Digest   string `json:"digest"`
			Platform struct {
				OS           string `json:"os"`
				Architecture string `json:"architecture"`
			} `json:"platform"`
		} `json:"manifests"`
	}
	if err := json.Unmarshal(body, &index); err != nil {
		return HostPackage{}, fmt.Errorf("host release index: %w", err)
	}
	digest := ""
	for _, m := range index.Manifests {
		if m.Platform.OS == osName && m.Platform.Architecture == "amd64" {
			digest = m.Digest
		}
	}
	if digest == "" {
		return HostPackage{}, fmt.Errorf("%w: %s has no %s package", ErrNoAgentRelease, version, osName)
	}
	body, _, err = r.get(ctx, base+"/manifests/"+digest, token)
	if err != nil {
		return HostPackage{}, err
	}
	var manifest struct {
		Layers []struct {
			Digest string `json:"digest"`
			Size   int64  `json:"size"`
		} `json:"layers"`
	}
	if err := json.Unmarshal(body, &manifest); err != nil || len(manifest.Layers) != 1 {
		return HostPackage{}, fmt.Errorf("host release %s/%s: expected one layer", version, osName)
	}
	layer := manifest.Layers[0]
	p := HostPackage{Version: version, OS: osName, URL: base + "/blobs/" + layer.Digest, Digest: layer.Digest, Size: layer.Size}
	if p.Signature, err = r.signature(ctx, osName, version, layer.Digest); err != nil {
		return HostPackage{}, err
	}
	r.pkgMu.Lock()
	if r.packages == nil {
		r.packages = map[string]HostPackage{}
	}
	r.packages[key] = p
	r.pkgMu.Unlock()
	return p, nil
}

// OpenPackage streams a package's layer (a .tar.gz) from the registry.
func (r *RegistryReleases) OpenPackage(ctx context.Context, p HostPackage) (io.ReadCloser, error) {
	response, _, err := r.do(ctx, http.MethodGet, p.URL, "")
	if err != nil {
		return nil, err
	}
	return response.Body, nil
}

// hostAnswer answers a host's own request: its group's state, and a package
// to move to when one is due.
func (e *Enrollment) hostAnswer(ctx context.Context, serial, cluster string, report AgentReport) (AgentControlAnswer, error) {
	if report.Host == nil || !hostNamePattern.MatchString(report.Host.Name) {
		return AgentControlAnswer{}, ErrEnrollRefused
	}
	state, err := e.store.hostCheckIn(ctx, cluster, *report.Host, report.State, report.Message)
	if err != nil {
		return AgentControlAnswer{}, err
	}
	answer := AgentControlAnswer{State: state.DesiredState, PollSeconds: AgentControlPoll}
	revoked, err := e.store.serialRevoked(ctx, serial)
	if err != nil {
		return AgentControlAnswer{}, err
	}
	if revoked {
		answer.State = AgentRemoved
	}
	if answer.State == AgentRun {
		answer.Update = e.hostUpdate(ctx, state, *report.Host)
		answer.HostApm = hostApmAnswer(state.HostApm)
	}
	return answer, nil
}

// hostUpdate is the package a running host should move to, or nil: the
// pinned version and, when the group updates by itself, the newest release,
// if newer than what the host runs.
func (e *Enrollment) hostUpdate(ctx context.Context, state AgentCluster, host HostReport) *HostUpdate {
	if e.hostReleases == nil || host.Arch != "x86_64" && host.Arch != "amd64" {
		return nil
	}
	target := ImageVersion(state.UpdateTo)
	if state.AutoUpdate {
		if latest, err := e.hostReleases.Latest(ctx); err == nil && (target == "" || NewerVersion(latest.Version, target)) {
			target = latest.Version
		}
	}
	if target == "" || !NewerVersion(target, host.Version) {
		return nil
	}
	p, err := e.hostReleases.Package(ctx, target, host.OS)
	if err != nil {
		return nil
	}
	from := p.URL
	if e.hostPackageLink != nil {
		from = e.hostPackageLink(p.Version, p.OS)
	}
	return &HostUpdate{Version: p.Version, URL: from, SHA256: strings.TrimPrefix(p.Digest, "sha256:"), Size: p.Size, Signature: p.Signature}
}

// hostCheckIn stores a host's report and returns its group's state.
func (a *SQLAdapter) hostCheckIn(ctx context.Context, cluster string, host HostReport, state, message string) (AgentCluster, error) {
	a.ensureSchema(ctx)
	sites, err := json.Marshal(cleanNames(host.IISSites, 100))
	if err != nil {
		return AgentCluster{}, err
	}
	var apm *string
	if host.Apm != nil {
		encoded, err := json.Marshal(cleanHostApmTargets(*host.Apm))
		if err != nil {
			return AgentCluster{}, err
		}
		text := string(encoded)
		apm = &text
	}
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return AgentCluster{}, err
	}
	defer tx.Rollback()
	if _, err := tx.ExecContext(ctx, `
		INSERT INTO observability.observability_agent_hosts
			(cluster, host, os, os_version, arch, version, platform, docker, iis, iis_sites, reported_state, message, apm_targets, last_seen_at, enrolled_at)
		VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10::jsonb, $11, $12, $13::jsonb, NOW(), NOW())
		ON CONFLICT (cluster, host) DO UPDATE SET os = EXCLUDED.os, os_version = EXCLUDED.os_version, arch = EXCLUDED.arch,
			version = EXCLUDED.version, platform = EXCLUDED.platform, docker = EXCLUDED.docker, iis = EXCLUDED.iis,
			iis_sites = EXCLUDED.iis_sites, apm_targets = EXCLUDED.apm_targets, reported_state = EXCLUDED.reported_state, message = EXCLUDED.message, last_seen_at = NOW()`,
		cluster, host.Name, clip(host.OS, 16), clip(host.OSVersion, 128), clip(host.Arch, 16), clip(host.Version, 64),
		clip(host.Platform, 16), host.Docker, host.IIS, string(sites), clip(state, 16), clip(message, 1024), apm); err != nil {
		return AgentCluster{}, err
	}
	group := AgentCluster{Cluster: cluster}
	var hostApm string
	if err := tx.QueryRowContext(ctx, `
		INSERT INTO observability.observability_agent_clusters (cluster, platform, reported_state, reported_image, reported_message, last_seen_at)
		VALUES ($1, $2, $3, $4, $5, NOW())
		ON CONFLICT (cluster) DO UPDATE SET platform = EXCLUDED.platform, reported_state = EXCLUDED.reported_state,
			reported_image = EXCLUDED.reported_image, reported_message = EXCLUDED.reported_message, last_seen_at = NOW()
		RETURNING desired_state, auto_update, update_to, host_apm::text`,
		cluster, HostPlatform, clip(state, 16), "artemis-sensor-host:"+clip(host.Version, 64), clip(message, 1024)).
		Scan(&group.DesiredState, &group.AutoUpdate, &group.UpdateTo, &hostApm); err != nil {
		return AgentCluster{}, err
	}
	group.HostApm = decodeHostApmChoices(hostApm)
	return group, tx.Commit()
}

func cleanNames(names []string, limit int) []string {
	out := []string{}
	for _, n := range names {
		if n = strings.TrimSpace(n); n != "" && len(out) < limit {
			out = append(out, clip(n, 128))
		}
	}
	return out
}

// recordHostEnrollment notes a host that enrolled in a group.
func recordHostEnrollment(ctx context.Context, tx *sql.Tx, cluster, host string) error {
	if _, err := tx.ExecContext(ctx, `
		INSERT INTO observability.observability_agent_clusters (cluster, platform) VALUES ($1, $2)
		ON CONFLICT (cluster) DO UPDATE SET platform = EXCLUDED.platform`, cluster, HostPlatform); err != nil {
		return err
	}
	if host == "" {
		return nil
	}
	_, err := tx.ExecContext(ctx, `
		INSERT INTO observability.observability_agent_hosts (cluster, host, enrolled_at) VALUES ($1, $2, NOW())
		ON CONFLICT (cluster, host) DO UPDATE SET enrolled_at = NOW()`, cluster, host)
	return err
}

// AgentHosts lists every group's hosts.
func (a *SQLAdapter) AgentHosts(ctx context.Context) (map[string][]AgentHost, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `
		SELECT cluster, host, os, os_version, arch, version, platform, docker, iis, iis_sites::text, reported_state, message, enrolled_at, last_seen_at, apm_targets::text
		FROM observability.observability_agent_hosts ORDER BY cluster, host`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := map[string][]AgentHost{}
	for rows.Next() {
		var cluster, sites string
		var h AgentHost
		var enrolled, seen sql.NullTime
		var apm sql.NullString
		if err := rows.Scan(&cluster, &h.Name, &h.OS, &h.OSVersion, &h.Arch, &h.Version, &h.Platform, &h.Docker, &h.IIS,
			&sites, &h.State, &h.Message, &enrolled, &seen, &apm); err != nil {
			return nil, err
		}
		if apm.Valid {
			if err := json.Unmarshal([]byte(apm.String), &h.Apm); err != nil || h.Apm == nil {
				h.Apm = []HostApmTarget{}
			}
		}
		if err := json.Unmarshal([]byte(sites), &h.IISSites); err != nil || h.IISSites == nil {
			h.IISSites = []string{}
		}
		if enrolled.Valid {
			h.EnrolledAt = &enrolled.Time
		}
		if seen.Valid {
			h.LastSeenAt = &seen.Time
		}
		out[cluster] = append(out[cluster], h)
	}
	return out, rows.Err()
}

// ForgetAgentHost drops a host from its group's list (a host taken out of
// service). Its certificate stays valid until the group is removed.
func (a *SQLAdapter) ForgetAgentHost(ctx context.Context, cluster, host, by string) error {
	if !enrollClusterPattern.MatchString(cluster) || !hostNamePattern.MatchString(host) {
		return ErrInvalidEnrollCluster
	}
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	result, err := tx.ExecContext(ctx, `DELETE FROM observability.observability_agent_hosts WHERE cluster = $1 AND host = $2`, cluster, host)
	if err != nil {
		return err
	}
	if n, _ := result.RowsAffected(); n == 0 {
		return ErrUnknownHost
	}
	if err := agentAudit(ctx, tx, cluster, "forget-host", by, map[string]any{"host": host}); err != nil {
		return err
	}
	return tx.Commit()
}

// HostGroupPlatform is what a group of hosts runs: "linux" or "windows" when
// every host runs it, "hosts" when they differ or none has enrolled yet, and
// "" for a Kubernetes cluster.
func HostGroupPlatform(c AgentCluster) string {
	if c.Platform != "hosts" {
		return ""
	}
	os := ""
	for _, h := range c.Hosts {
		switch {
		case os == "":
			os = strings.ToLower(h.OS)
		case os != strings.ToLower(h.OS):
			return "hosts"
		}
	}
	if os == PlatformLinux || os == PlatformWindows {
		return os
	}
	return "hosts"
}
