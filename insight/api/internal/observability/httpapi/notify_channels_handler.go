package httpapi

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"

	"artemis-insight/internal/observability/artemis"
)

// ObservabilityNotifyChannels keeps the alert channels and tries them.
type ObservabilityNotifyChannels interface {
	NotifyChannels(ctx context.Context) ([]artemis.NotifyChannel, error)
	NotifyChannelsFor(ctx context.Context, w artemis.Workspace) ([]artemis.NotifyChannelOption, error)
	SaveNotifyChannel(ctx context.Context, id int64, in artemis.NotifyChannelInput, by string) (artemis.NotifyChannel, error)
	DeleteNotifyChannel(ctx context.Context, id int64, by string) error
	TestNotifyChannel(ctx context.Context, id int64) error
}

// WithNotifyChannels adds alert channels; mailReady reports whether the server
// has a mail relay.
func (h *ObservabilityHandler) WithNotifyChannels(store ObservabilityNotifyChannels, mailReady func() bool) *ObservabilityHandler {
	h.notifyChannels, h.notifyMailOn = store, mailReady
	return h
}

func (h *ObservabilityHandler) notifyChannelAdmin(w http.ResponseWriter, caller observabilityCaller) bool {
	if !caller.admin {
		writeJSONError(w, http.StatusForbidden, "Only administrators manage notifications")
		return false
	}
	if h.notifyChannels == nil {
		writeJSONError(w, http.StatusServiceUnavailable, "Notifications are unavailable")
		return false
	}
	return true
}

// monitorChannels is what the workspace's monitors may choose; monitors are
// still listed when it cannot be read.
func (h *ObservabilityHandler) monitorChannels(r *http.Request, ws artemis.Workspace) []artemis.NotifyChannelOption {
	if h.notifyChannels == nil {
		return []artemis.NotifyChannelOption{}
	}
	options, err := h.notifyChannels.NotifyChannelsFor(r.Context(), ws)
	if err != nil {
		h.logFailure(r, "monitor channels", err)
		return []artemis.NotifyChannelOption{}
	}
	return options
}

// notifyChannelList: GET every channel (never a secret) and whether the server
// can send mail.
func (h *ObservabilityHandler) notifyChannelList(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if !h.notifyChannelAdmin(w, caller) {
		return
	}
	if r.Method != http.MethodGet {
		writeMethodNotAllowed(w, "GET, OPTIONS")
		return
	}
	channels, err := h.notifyChannels.NotifyChannels(r.Context())
	if err != nil {
		h.logFailure(r, "notify channels", err)
		writeJSONError(w, http.StatusInternalServerError, "The channels could not be read")
		return
	}
	writeJSON(w, r, http.StatusOK, map[string]any{"channels": channels, "email_ready": h.notifyMailOn != nil && h.notifyMailOn()})
}

// notifyChannel: PUT makes a channel, or changes ?id; DELETE ?id removes it.
func (h *ObservabilityHandler) notifyChannel(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if !h.notifyChannelAdmin(w, caller) {
		return
	}
	if r.Method != http.MethodPut && r.Method != http.MethodDelete {
		writeMethodNotAllowed(w, "PUT, DELETE, OPTIONS")
		return
	}
	id, ok := requestID(w, r)
	if !ok {
		return
	}
	if r.Method == http.MethodDelete {
		if err := h.notifyChannels.DeleteNotifyChannel(r.Context(), id, caller.username); err != nil {
			h.notifyChannelFailure(w, r, "notify channel delete", "The channel could not be deleted", err)
			return
		}
		writeJSON(w, r, http.StatusOK, map[string]any{"deleted": true})
		return
	}
	var in artemis.NotifyChannelInput
	if err := json.NewDecoder(io.LimitReader(r.Body, 32<<10)).Decode(&in); err != nil {
		writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
		return
	}
	saved, err := h.notifyChannels.SaveNotifyChannel(r.Context(), id, in, caller.username)
	if err != nil {
		h.notifyChannelFailure(w, r, "notify channel save", "The channel could not be saved", err)
		return
	}
	writeJSON(w, r, http.StatusOK, map[string]any{"channel": saved})
}

func (h *ObservabilityHandler) notifyChannelFailure(w http.ResponseWriter, r *http.Request, what, message string, err error) {
	switch {
	case errors.Is(err, artemis.ErrInvalidNotifyChannel):
		writeJSONError(w, http.StatusBadRequest, artemis.NotifyChannelReason(err))
	case errors.Is(err, artemis.ErrNotifyChannelNotFound):
		writeJSONError(w, http.StatusNotFound, "This channel no longer exists")
	default:
		h.logFailure(r, what, err)
		writeJSONError(w, http.StatusInternalServerError, message)
	}
}

// notifyChannelTest: POST ?id sends a test message now. 200 carries how it
// went, since a refusal by the other side is an answer, not a failure here.
func (h *ObservabilityHandler) notifyChannelTest(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if !h.notifyChannelAdmin(w, caller) {
		return
	}
	if r.Method != http.MethodPost {
		writeMethodNotAllowed(w, "POST, OPTIONS")
		return
	}
	id, ok := requestID(w, r)
	if !ok {
		return
	}
	err := h.notifyChannels.TestNotifyChannel(r.Context(), id)
	switch {
	case err == nil:
		writeJSON(w, r, http.StatusOK, map[string]any{"sent": true, "error": ""})
	case errors.Is(err, artemis.ErrNotifyServerLocked):
		writeJSONError(w, http.StatusConflict, "Sending is disabled on the server ("+artemis.NotifyEnv+")")
	case errors.Is(err, artemis.ErrNotifyChannelNotFound):
		writeJSONError(w, http.StatusNotFound, "This channel no longer exists")
	default:
		h.logFailure(r, "notify channel test", err)
		writeJSON(w, r, http.StatusOK, map[string]any{"sent": false, "error": err.Error()})
	}
}
