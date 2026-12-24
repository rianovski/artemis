package httpapi

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"strconv"
	"strings"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// Observability › Security › Signals (SIEM phase S0). Every route needs the
// opt-in observability:siem permission on top of Observability and the
// workspace grant; guests read and never triage.
//
//	GET /api/v1/observability/siem-signals?cluster&project&range  the workspace's signals
//	GET /api/v1/observability/siem-paths?cluster&project&range    the same signals joined into attack paths
//	GET /api/v1/observability/siem-signal?cluster&project&id      one signal, rule, timeline, related
//	PUT /api/v1/observability/siem-signal?cluster&project         {id, action: status|assign|note, …}

// ObservabilitySiemStore keeps signals; artemis.SQLAdapter is the real one.
type ObservabilitySiemStore interface {
	SiemCursor(ctx context.Context, source string) (*time.Time, error)
	SiemSignalList(ctx context.Context, cluster string, namespaces []string, since time.Time) ([]artemis.SiemSignal, error)
	artemis.SiemRuleDetections
	SiemSignalDetail(ctx context.Context, cluster string, namespaces []string, id int64) (*artemis.SiemSignalDetail, error)
	UpdateSiemSignal(ctx context.Context, cluster string, namespaces []string, change artemis.SiemChange, actor string) error
}

// observabilitySiemMetrics reads the workspace's namespaces and detection trend.
type observabilitySiemMetrics interface {
	WorkspaceNamespaces(ctx context.Context, w artemis.Workspace) ([]string, error)
	SiemTrend(ctx context.Context, w artemis.Workspace, r artemis.Range, namespaces []string, rules artemis.SiemRuleDetections) artemis.SiemTrend
}

// observabilitySiemPaths joins signals into attack paths.
type observabilitySiemPaths interface {
	SiemPaths(ctx context.Context, w artemis.Workspace, r artemis.Range, signals []artemis.SiemSignal) *artemis.SiemPaths
}

func (h *ObservabilityHandler) siem(w http.ResponseWriter, r *http.Request, caller observabilityCaller, sub string) {
	store, okStore := h.issues.(ObservabilitySiemStore)
	metrics, okMetrics := h.metrics.(observabilitySiemMetrics)
	if !okStore || !okMetrics {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	if !caller.siem {
		writeJSONError(w, http.StatusForbidden, "You do not have access to security signals")
		return
	}
	allowed := r.Method == http.MethodGet || (sub == "siem-signal" && r.Method == http.MethodPut)
	if !allowed {
		if sub == "siem-signal" {
			writeMethodNotAllowed(w, "GET, PUT, OPTIONS")
		} else {
			writeMethodNotAllowed(w, "GET, OPTIONS")
		}
		return
	}
	ws, ok := h.workspaceFor(w, r, caller)
	if !ok {
		return
	}
	namespaces, err := metrics.WorkspaceNamespaces(r.Context(), ws)
	if err != nil {
		h.logFailure(r, "siem namespaces", err)
		writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
		return
	}
	namespaces = artemis.SiemNamespaces(ws, namespaces)
	switch {
	case sub == "siem-signals" || sub == "siem-paths":
		rng, ok := artemis.ParseRange(r.URL.Query().Get("range"))
		if !ok {
			writeJSONError(w, http.StatusBadRequest, "unknown range")
			return
		}
		end := time.Now()
		if !rng.End.IsZero() {
			end = rng.End
		}
		signals, err := store.SiemSignalList(r.Context(), ws.Cluster, namespaces, end.Add(-rng.Duration))
		if err != nil {
			h.logFailure(r, "siem signals", err)
			writeJSONError(w, http.StatusInternalServerError, "Signals cannot be read right now. Try again in a moment.")
			return
		}
		if sub == "siem-paths" {
			paths, ok := h.metrics.(observabilitySiemPaths)
			if !ok {
				writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
				return
			}
			writeJSON(w, r, http.StatusOK, paths.SiemPaths(r.Context(), ws, rng, signals))
			return
		}
		until, err := store.SiemCursor(r.Context(), "artemis-threat")
		if err != nil {
			h.logFailure(r, "siem cursor", err)
		}
		// Every rule a signal can name: the agent's, the built-in detection
		// rules and the workspace's own.
		catalog := artemis.SiemRuleCatalog(nil)
		if rules, ok := h.issues.(ObservabilitySiemRulesStore); ok {
			if custom, err := rules.CustomSiemRules(r.Context(), ws.Cluster, ws.Project); err == nil {
				catalog = artemis.SiemRuleCatalog(custom)
			}
		}
		trend := metrics.SiemTrend(r.Context(), ws, rng, namespaces, store)
		writeJSON(w, r, http.StatusOK, artemis.SiemSignals{Workspace: ws, Range: rng.Key, GeneratedAt: time.Now().UTC(), IngestedUntil: until,
			Signals: signals, Trend: trend.Series, TrendMissing: trend.Missing,
			TrendRulesUncounted: trend.RulesUncounted, TrendRulesFrom: trend.RulesFrom, Rules: catalog})
	case r.Method == http.MethodGet:
		id, err := strconv.ParseInt(r.URL.Query().Get("id"), 10, 64)
		if err != nil || id <= 0 {
			writeJSONError(w, http.StatusBadRequest, "invalid signal")
			return
		}
		detail, err := store.SiemSignalDetail(r.Context(), ws.Cluster, namespaces, id)
		if errors.Is(err, artemis.ErrUnknownSignal) {
			writeJSONError(w, http.StatusNotFound, "signal not found")
			return
		}
		if err != nil {
			h.logFailure(r, "siem signal", err)
			writeJSONError(w, http.StatusInternalServerError, "The signal cannot be read right now. Try again in a moment.")
			return
		}
		writeJSON(w, r, http.StatusOK, detail)
	default:
		if caller.role == "guest" && !caller.admin {
			writeJSONError(w, http.StatusForbidden, "Guests cannot triage signals")
			return
		}
		var change artemis.SiemChange
		if err := json.NewDecoder(io.LimitReader(r.Body, 8<<10)).Decode(&change); err != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		// "me" assigns the caller; any other non-empty name is refused, so a
		// signal is never assigned to someone by a typed name.
		if change.Action == "assign" {
			switch strings.TrimSpace(change.Assignee) {
			case "me":
				change.Assignee = caller.username
			case "":
			default:
				writeJSONError(w, http.StatusBadRequest, "a signal is assigned to yourself or to nobody")
				return
			}
		}
		err := store.UpdateSiemSignal(r.Context(), ws.Cluster, namespaces, change, caller.username)
		switch {
		case errors.Is(err, artemis.ErrInvalidSiemChange):
			writeJSONError(w, http.StatusBadRequest, strings.TrimPrefix(err.Error(), "artemis: "))
			return
		case errors.Is(err, artemis.ErrUnknownSignal):
			writeJSONError(w, http.StatusNotFound, "signal not found")
			return
		case err != nil:
			h.logFailure(r, "siem signal change", err)
			writeJSONError(w, http.StatusInternalServerError, "The change could not be saved")
			return
		}
		detail, err := store.SiemSignalDetail(r.Context(), ws.Cluster, namespaces, change.ID)
		if err != nil {
			h.logFailure(r, "siem signal", err)
			writeJSON(w, r, http.StatusOK, map[string]any{"id": change.ID})
			return
		}
		writeJSON(w, r, http.StatusOK, detail)
	}
}
