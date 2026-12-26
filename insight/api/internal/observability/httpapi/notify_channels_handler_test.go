package httpapi

import (
	"context"
	"errors"
	"net/http"
	"strings"
	"testing"

	"artemis-insight/internal/observability/artemis"
)

type fakeNotifyChannels struct {
	saved int
	test  error
}

func (f *fakeNotifyChannels) NotifyChannels(context.Context) ([]artemis.NotifyChannel, error) {
	return []artemis.NotifyChannel{{ID: 1, Name: "Ops", Kind: artemis.NotifySlack, SecretSet: true}}, nil
}
func (f *fakeNotifyChannels) NotifyChannelsFor(context.Context, artemis.Workspace) ([]artemis.NotifyChannelOption, error) {
	return []artemis.NotifyChannelOption{{ID: 1, Name: "Ops", Kind: artemis.NotifySlack}}, nil
}
func (f *fakeNotifyChannels) SaveNotifyChannel(_ context.Context, id int64, in artemis.NotifyChannelInput, _ string) (artemis.NotifyChannel, error) {
	in, err := in.Valid(id == 0)
	if err != nil {
		return artemis.NotifyChannel{}, err
	}
	f.saved++
	return artemis.NotifyChannel{ID: 1, Name: in.Name}, nil
}
func (f *fakeNotifyChannels) DeleteNotifyChannel(context.Context, int64, string) error {
	return artemis.ErrNotifyChannelNotFound
}
func (f *fakeNotifyChannels) TestNotifyChannel(context.Context, int64) error { return f.test }

func TestAlertChannels(t *testing.T) {
	store := &fakeNotifyChannels{}
	handler := func(role string) http.Handler {
		h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: role, permission: true, username: "ana"})
		return h.(*ObservabilityHandler).WithNotifyChannels(store, func() bool { return true })
	}
	for _, c := range [][2]string{{http.MethodGet, "/notify-channels"}, {http.MethodPut, "/notify-channel"}, {http.MethodDelete, "/notify-channel?id=1"}, {http.MethodPost, "/notify-channel-test?id=1"}} {
		if r := monitorRequest(handler("leader"), c[0], c[1], "{}"); r.Code != http.StatusForbidden {
			t.Errorf("%s %s for a leader = %d", c[0], c[1], r.Code)
		}
	}
	admin := handler("admin")
	if r := monitorRequest(admin, http.MethodGet, "/notify-channels", ""); r.Code != 200 || !strings.Contains(r.Body.String(), `"email_ready":true`) {
		t.Errorf("list = %d %s", r.Code, r.Body)
	}
	if r := monitorRequest(admin, http.MethodPut, "/notify-channel", `{"name":"x","kind":"slack","secret":"https://example.com","teams":["lab"]}`); r.Code != 400 || !strings.Contains(r.Body.String(), "hooks.slack.com") || strings.Contains(r.Body.String(), "artemis: invalid") {
		t.Errorf("a wrong address = %d %s", r.Code, r.Body)
	}
	if r := monitorRequest(admin, http.MethodPut, "/notify-channel", `{"name":"x","kind":"email","target":"a@example.com","teams":["lab"]}`); r.Code != 200 || store.saved != 1 {
		t.Errorf("save = %d %s", r.Code, r.Body)
	}
	if r := monitorRequest(admin, http.MethodDelete, "/notify-channel?id=9", ""); r.Code != 404 {
		t.Errorf("delete of nothing = %d", r.Code)
	}
	for _, c := range []struct {
		err  error
		code int
		text string
	}{{nil, 200, `"sent":true`}, {errors.New("Slack answered 404: no_service"), 200, "no_service"}, {artemis.ErrNotifyServerLocked, 409, "OBSERVABILITY_NOTIFY_ENABLED"}} {
		store.test = c.err
		if r := monitorRequest(admin, http.MethodPost, "/notify-channel-test?id=1", ""); r.Code != c.code || !strings.Contains(r.Body.String(), c.text) {
			t.Errorf("test with %v = %d %s", c.err, r.Code, r.Body)
		}
	}
}
