package httpapi

import (
	"context"
	"net/http"
	"strings"
	"testing"

	"artemis-insight/internal/observability/artemis"
)

type fakeNotifyAdmin struct {
	enabled bool
	by      string
	routes  []artemis.NotifyRoute
	deleted []string
}

func (f *fakeNotifyAdmin) NotifySettings(context.Context) (artemis.NotifySettings, error) {
	return artemis.NotifySettings{Enabled: f.enabled}, nil
}

func (f *fakeNotifyAdmin) SetNotifyEnabled(_ context.Context, enabled bool, by string) (artemis.NotifySettings, error) {
	f.enabled, f.by = enabled, by
	return artemis.NotifySettings{Enabled: enabled}, nil
}

func (f *fakeNotifyAdmin) NotifyRoutes(context.Context) ([]artemis.NotifyRoute, error) {
	return f.routes, nil
}

func (f *fakeNotifyAdmin) SaveNotifyRoute(_ context.Context, r artemis.NotifyRoute, _ string) error {
	if err := r.Validate(); err != nil {
		return err
	}
	f.routes = append(f.routes, r)
	return nil
}

func (f *fakeNotifyAdmin) DeleteNotifyRoute(_ context.Context, team, _ string) error {
	f.deleted = append(f.deleted, team)
	return nil
}

func (f *fakeNotifyAdmin) NotifyTeams(context.Context) ([]string, error) {
	return []string{"lab"}, nil
}

func (f *fakeNotifyAdmin) NotifyOutbox(context.Context, int) ([]artemis.NotifyOutboxRow, error) {
	return []artemis.NotifyOutboxRow{{ID: 1, Status: artemis.NotifyHeld, Recipient: "19:secret-chat"}}, nil
}

func notifyHandler(store *fakeNotifyAdmin, role string, serverOn bool) http.Handler {
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: role, permission: true, teams: "lab"})
	return h.(*ConsoleObservabilityHandler).WithNotify(store, func() bool { return serverOn })
}

func TestNotificationSettingsAreForAdministrators(t *testing.T) {
	store := &fakeNotifyAdmin{}
	for _, path := range []string{"/notify-settings", "/notify-routes", "/notify-outbox"} {
		response := monitorRequest(notifyHandler(store, "leader", true), http.MethodGet, path, "")
		if response.Code != http.StatusForbidden {
			t.Errorf("%s as a leader = %d", path, response.Code)
		}
	}
	response := monitorRequest(notifyHandler(store, "admin", false), http.MethodPut, "/notify-settings", `{"enabled":true,"confirm":true}`)
	if response.Code != http.StatusOK || !store.enabled {
		t.Fatalf("admin save = %d %s", response.Code, response.Body.String())
	}
}

func TestTurningNotificationsOnNeedsAConfirmation(t *testing.T) {
	store := &fakeNotifyAdmin{}
	response := monitorRequest(notifyHandler(store, "admin", true), http.MethodPut, "/notify-settings", `{"enabled":true}`)
	if response.Code != http.StatusBadRequest || store.enabled {
		t.Fatalf("unconfirmed on = %d, enabled %v", response.Code, store.enabled)
	}
	store.enabled = true
	response = monitorRequest(notifyHandler(store, "admin", true), http.MethodPut, "/notify-settings", `{"enabled":false}`)
	if response.Code != http.StatusOK || store.enabled {
		t.Fatalf("off = %d, enabled %v", response.Code, store.enabled)
	}
}

func TestNotificationSettingsShowTheServerLockAsABooleanOnly(t *testing.T) {
	for _, on := range []bool{false, true} {
		response := monitorRequest(notifyHandler(&fakeNotifyAdmin{}, "admin", on), http.MethodGet, "/notify-settings", "")
		want := `"server_enabled":false`
		if on {
			want = `"server_enabled":true`
		}
		if !strings.Contains(response.Body.String(), want) {
			t.Errorf("server on %v: %s", on, response.Body.String())
		}
	}
}

func TestNotificationRoutesValidateAndRemove(t *testing.T) {
	store := &fakeNotifyAdmin{}
	h := notifyHandler(store, "admin", false)
	if r := monitorRequest(h, http.MethodPut, "/notify-routes", `{"team_id":"lab","chat_id":"19:a b"}`); r.Code != http.StatusBadRequest {
		t.Fatalf("a chat id with a space = %d", r.Code)
	}
	if r := monitorRequest(h, http.MethodPut, "/notify-routes", `{"team_id":"lab","chat_id":"19:abc@thread.v2","dm_critical":true}`); r.Code != http.StatusOK || len(store.routes) != 1 {
		t.Fatalf("save = %d", r.Code)
	}
	if r := monitorRequest(h, http.MethodPut, "/notify-routes", `{"team_id":"lab","chat_id":""}`); r.Code != http.StatusOK || len(store.deleted) != 1 {
		t.Fatalf("remove = %d", r.Code)
	}
}

func TestNotificationOutboxDoesNotListRecipients(t *testing.T) {
	response := monitorRequest(notifyHandler(&fakeNotifyAdmin{}, "admin", false), http.MethodGet, "/notify-outbox", "")
	if response.Code != http.StatusOK || strings.Contains(response.Body.String(), "secret-chat") || !strings.Contains(response.Body.String(), `"held"`) {
		t.Fatalf("outbox = %d %s", response.Code, response.Body.String())
	}
}

// Where Artemis Insight is not the control plane notifications are not wired: an
// administrator's reads say so (200, control_plane false), changes still fail.
func TestNotificationsElsewhereAreNotAFailure(t *testing.T) {
	admin := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin", permission: true, teams: "lab"})
	for _, path := range []string{"/notify-settings", "/notify-outbox"} {
		response := monitorRequest(admin, http.MethodGet, path, "")
		if response.Code != http.StatusOK || !strings.Contains(response.Body.String(), `"control_plane":false`) {
			t.Errorf("GET %s without notifications = %d %s", path, response.Code, response.Body.String())
		}
	}
	if response := monitorRequest(admin, http.MethodPut, "/notify-settings", `{"enabled":true,"confirm":true}`); response.Code != http.StatusServiceUnavailable {
		t.Errorf("PUT without notifications = %d", response.Code)
	}
	leader := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "leader", permission: true, teams: "lab"})
	if response := monitorRequest(leader, http.MethodGet, "/notify-settings", ""); response.Code != http.StatusForbidden {
		t.Errorf("a leader without notifications = %d", response.Code)
	}
}
