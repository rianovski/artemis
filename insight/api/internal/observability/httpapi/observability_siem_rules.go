package httpapi

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"strings"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// Observability › Security › Detection rules (SIEM phase S1). Every route
// needs observability:siem on top of Observability and the workspace grant;
// changing a rule needs an administrator or a leader.
//
//	GET    /api/v1/observability/siem-rules?cluster&project         built-in and custom rules as they stand for the workspace
//	PUT    /api/v1/observability/siem-rule-setting?cluster&project  {rule, enabled}
//	POST   /api/v1/observability/siem-rule?cluster&project          a new custom rule
//	PUT    /api/v1/observability/siem-rule?cluster&project          {id, …} a changed custom rule
//	DELETE /api/v1/observability/siem-rule?cluster&project&id       removes a custom rule (its signals stay)
//	POST   /api/v1/observability/siem-rule-test?cluster&project     what a rule would have found

// ObservabilitySiemRulesStore keeps detection rules; artemis.SQLAdapter is the real one.
type ObservabilitySiemRulesStore interface {
	CustomSiemRules(ctx context.Context, cluster, project string) ([]artemis.SiemDetectionRule, error)
	CreateSiemRule(ctx context.Context, w artemis.Workspace, r artemis.SiemDetectionRule, actor string) (artemis.SiemDetectionRule, error)
	UpdateSiemRule(ctx context.Context, w artemis.Workspace, r artemis.SiemDetectionRule, actor string) (artemis.SiemDetectionRule, error)
	DeleteSiemRule(ctx context.Context, w artemis.Workspace, id, actor string) error
	SiemRuleSettings(ctx context.Context) ([]artemis.SiemRuleSetting, error)
	SetSiemRuleSetting(ctx context.Context, w artemis.Workspace, rule string, enabled bool, actor string) error
	SiemRuleStates(ctx context.Context) (map[string]artemis.SiemRuleState, error)
	SiemRuleCounts(ctx context.Context, cluster string, namespaces []string, since time.Time) (map[string]artemis.SiemRuleCount, error)
}

type observabilitySiemRulesMetrics interface {
	WorkspaceNamespaces(ctx context.Context, w artemis.Workspace) ([]string, error)
	TestSiemRule(ctx context.Context, w artemis.Workspace, namespaces []string, r artemis.SiemDetectionRule) (*artemis.SiemRuleTest, error)
}

func isSiemRulesRoute(sub string) bool {
	return sub == "siem-rules" || sub == "siem-rule" || sub == "siem-rule-setting" || sub == "siem-rule-test"
}

func (h *ObservabilityHandler) siemRules(w http.ResponseWriter, r *http.Request, caller observabilityCaller, sub string) {
	store, okStore := h.issues.(ObservabilitySiemRulesStore)
	metrics, okMetrics := h.metrics.(observabilitySiemRulesMetrics)
	if !okStore || !okMetrics {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	if !caller.siem {
		writeJSONError(w, http.StatusForbidden, "You do not have access to security signals")
		return
	}
	methods := map[string]string{"siem-rules": "GET", "siem-rule-setting": "PUT", "siem-rule": "POST, PUT, DELETE", "siem-rule-test": "POST"}[sub]
	if !strings.Contains(methods, r.Method) {
		writeMethodNotAllowed(w, methods+", OPTIONS")
		return
	}
	ws, ok := h.workspaceFor(w, r, caller)
	if !ok {
		return
	}
	canEdit := caller.admin || caller.leader
	if r.Method != http.MethodGet && !canEdit {
		writeJSONError(w, http.StatusForbidden, "Only administrators and leaders change detection rules")
		return
	}
	ctx := r.Context()
	switch sub {
	case "siem-rules":
		namespaces, err := metrics.WorkspaceNamespaces(ctx, ws)
		if err != nil {
			h.logFailure(r, "siem rules namespaces", err)
			writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
			return
		}
		custom, err := store.CustomSiemRules(ctx, ws.Cluster, ws.Project)
		var settings []artemis.SiemRuleSetting
		var states map[string]artemis.SiemRuleState
		var counts map[string]artemis.SiemRuleCount
		if err == nil {
			settings, err = store.SiemRuleSettings(ctx)
		}
		if err == nil {
			states, err = store.SiemRuleStates(ctx)
		}
		if err == nil {
			counts, err = store.SiemRuleCounts(ctx, ws.Cluster, artemis.SiemNamespaces(ws, namespaces), time.Now().Add(-24*time.Hour))
		}
		if err != nil {
			h.logFailure(r, "siem rules", err)
			writeJSONError(w, http.StatusInternalServerError, "Detection rules cannot be read right now. Try again in a moment.")
			return
		}
		writeJSON(w, r, http.StatusOK, artemis.BuildSiemRulesPage(ws, custom, settings, states, counts, canEdit, time.Now()))
	case "siem-rule-setting":
		var body struct {
			Rule    string `json:"rule"`
			Enabled bool   `json:"enabled"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 4<<10)).Decode(&body); err != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		if !h.siemRuleOfWorkspace(ctx, store, ws, body.Rule) {
			writeJSONError(w, http.StatusNotFound, "rule not found")
			return
		}
		if err := store.SetSiemRuleSetting(ctx, ws, body.Rule, body.Enabled, caller.username); err != nil {
			h.logFailure(r, "siem rule setting", err)
			writeJSONError(w, http.StatusInternalServerError, "The change could not be saved")
			return
		}
		writeJSON(w, r, http.StatusOK, map[string]any{"rule": body.Rule, "enabled": body.Enabled})
	case "siem-rule":
		if r.Method == http.MethodDelete {
			err := store.DeleteSiemRule(ctx, ws, r.URL.Query().Get("id"), caller.username)
			if !h.siemRuleError(w, r, err) {
				writeJSON(w, r, http.StatusOK, map[string]any{"id": r.URL.Query().Get("id"), "deleted": true})
			}
			return
		}
		var rule artemis.SiemDetectionRule
		if err := json.NewDecoder(io.LimitReader(r.Body, 16<<10)).Decode(&rule); err != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		var saved artemis.SiemDetectionRule
		var err error
		status := http.StatusOK
		if r.Method == http.MethodPost {
			saved, err = store.CreateSiemRule(ctx, ws, rule, caller.username)
			status = http.StatusCreated
		} else {
			saved, err = store.UpdateSiemRule(ctx, ws, rule, caller.username)
		}
		if !h.siemRuleError(w, r, err) {
			writeJSON(w, r, status, saved)
		}
	case "siem-rule-test":
		var rule artemis.SiemDetectionRule
		if err := json.NewDecoder(io.LimitReader(r.Body, 16<<10)).Decode(&rule); err != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		namespaces, err := metrics.WorkspaceNamespaces(ctx, ws)
		if err != nil {
			h.logFailure(r, "siem rule test namespaces", err)
			writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
			return
		}
		result, err := metrics.TestSiemRule(ctx, ws, namespaces, rule)
		switch {
		case errors.Is(err, artemis.ErrInvalidSiemRule):
			writeJSONError(w, http.StatusBadRequest, ruleProblem(err))
		case errors.Is(err, artemis.ErrSiemNoScope):
			writeJSONError(w, http.StatusConflict, "This workspace has no namespaces yet, so the rule has nothing to read.")
		case errors.Is(err, context.DeadlineExceeded):
			writeJSONError(w, http.StatusUnprocessableEntity, "The search is too broad to test in time. Add a term that narrows it.")
		case err != nil:
			h.logFailure(r, "siem rule test", err)
			writeJSONError(w, http.StatusBadGateway, "The rule could not be tested right now. Try again in a moment.")
		default:
			writeJSON(w, r, http.StatusOK, result)
		}
	}
}

// siemRuleOfWorkspace: a built-in rule, or one of the workspace's own.
func (h *ObservabilityHandler) siemRuleOfWorkspace(ctx context.Context, store ObservabilitySiemRulesStore, ws artemis.Workspace, id string) bool {
	for _, r := range artemis.SiemBuiltinRules() {
		if r.ID == id {
			return true
		}
	}
	custom, err := store.CustomSiemRules(ctx, ws.Cluster, ws.Project)
	if err != nil {
		return false
	}
	for _, r := range custom {
		if r.ID == id {
			return true
		}
	}
	return false
}

func ruleProblem(err error) string {
	return strings.TrimPrefix(strings.TrimPrefix(err.Error(), "artemis: "), "invalid rule: ")
}

// siemRuleError answers a failed rule change and says whether it did.
func (h *ObservabilityHandler) siemRuleError(w http.ResponseWriter, r *http.Request, err error) bool {
	switch {
	case err == nil:
		return false
	case errors.Is(err, artemis.ErrInvalidSiemRule):
		writeJSONError(w, http.StatusBadRequest, ruleProblem(err))
	case errors.Is(err, artemis.ErrUnknownSiemRule):
		writeJSONError(w, http.StatusNotFound, "rule not found")
	default:
		h.logFailure(r, "siem rule change", err)
		writeJSONError(w, http.StatusInternalServerError, "The rule could not be saved")
	}
	return true
}
