package httpapi

import (
	"context"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"artemis-insight/internal/observability/artemis"
)

type fakeEnrollment struct {
	err     error
	renewed bool
}

func (f *fakeEnrollment) EnrollAs(context.Context, string, string, string, string, string) (artemis.EnrollIssued, error) {
	return artemis.EnrollIssued{Certificate: "cert", TrustBundle: "bundle"}, f.err
}

func (f *fakeEnrollment) Renew(context.Context, string, string, string) (artemis.EnrollIssued, error) {
	f.renewed = true
	return artemis.EnrollIssued{Certificate: "renewed", TrustBundle: "bundle"}, f.err
}

func (f *fakeEnrollment) Control(_ context.Context, certificate, _, _ string) (artemis.AgentControlAnswer, error) {
	return artemis.AgentControlAnswer{State: artemis.AgentPaused, PollSeconds: 60}, f.err
}

func (f *fakeEnrollment) RevokedAgentSerials(context.Context) ([]string, error) {
	return []string{"0A1B", "FF"}, f.err
}

func enrollRequest(t *testing.T, h http.Handler, method, path, body string) *httptest.ResponseRecorder {
	t.Helper()
	recorder := httptest.NewRecorder()
	h.ServeHTTP(recorder, httptest.NewRequest(method, path, strings.NewReader(body)))
	return recorder
}

func TestArtemisEnrollAnswers(t *testing.T) {
	fake := &fakeEnrollment{}
	h := NewArtemisEnrollHandler(fake)
	if got := enrollRequest(t, h, http.MethodGet, ArtemisEnrollRoutes[0], ""); got.Code != http.StatusMethodNotAllowed {
		t.Errorf("GET: %d", got.Code)
	}
	if got := enrollRequest(t, h, http.MethodPost, ArtemisEnrollRoutes[0], "{"); got.Code != http.StatusBadRequest {
		t.Errorf("bad JSON: %d", got.Code)
	}
	if got := enrollRequest(t, h, http.MethodPost, ArtemisEnrollRoutes[0], `{"token":"t"}`); got.Code != http.StatusOK || !strings.Contains(got.Body.String(), "cert") {
		t.Errorf("enroll: %d %s", got.Code, got.Body)
	}
	if got := enrollRequest(t, h, http.MethodPost, ArtemisEnrollRoutes[1], `{}`); got.Code != http.StatusOK || !fake.renewed {
		t.Errorf("renew: %d", got.Code)
	}
}

func TestArtemisEnrollHidesWhyItRefused(t *testing.T) {
	refused := enrollRequest(t, NewArtemisEnrollHandler(&fakeEnrollment{err: artemis.ErrEnrollRefused}), http.MethodPost, ArtemisEnrollRoutes[0], `{}`)
	if refused.Code != http.StatusForbidden || !strings.Contains(refused.Body.String(), artemisEnrollRefusal) {
		t.Errorf("refused: %d %s", refused.Code, refused.Body)
	}
	failed := enrollRequest(t, NewArtemisEnrollHandler(&fakeEnrollment{err: errors.New("db at 10.0.0.1 down")}), http.MethodPost, ArtemisEnrollRoutes[0], `{}`)
	if failed.Code != http.StatusServiceUnavailable || strings.Contains(failed.Body.String(), "10.0.0.1") {
		t.Errorf("failed: %d %s", failed.Code, failed.Body)
	}
}

func TestArtemisEnrollLimitsRequests(t *testing.T) {
	h := NewArtemisEnrollHandler(&fakeEnrollment{})
	now := time.Now()
	for i := 0; i < artemisEnrollPerMinute; i++ {
		if !h.enroll.allow(now) {
			t.Fatalf("refused request %d", i)
		}
	}
	if h.enroll.allow(now) {
		t.Error("one over the limit passed")
	}
	if !h.control.allow(now) {
		t.Error("enrollment used up the controllers' allowance")
	}
	if !h.enroll.allow(now.Add(time.Minute)) {
		t.Error("the next minute is still refused")
	}
}

func TestArtemisControlAndRevokedList(t *testing.T) {
	h := NewArtemisEnrollHandler(&fakeEnrollment{})
	if got := enrollRequest(t, h, http.MethodPost, "/api/public/artemis/control", `{"certificate":"c","payload":"{}","signature":"s"}`); got.Code != http.StatusOK || !strings.Contains(got.Body.String(), `"state":"paused"`) {
		t.Errorf("control: %d %s", got.Code, got.Body)
	}
	if got := enrollRequest(t, h, http.MethodGet, "/api/public/artemis/control", ""); got.Code != http.StatusMethodNotAllowed {
		t.Errorf("GET control: %d", got.Code)
	}
	got := enrollRequest(t, h, http.MethodGet, "/api/public/artemis/revoked", "")
	if got.Code != http.StatusOK || got.Body.String() != "0A1B\nFF\n" || !strings.HasPrefix(got.Header().Get("Content-Type"), "text/plain") {
		t.Errorf("revoked: %d %q", got.Code, got.Body)
	}
	refused := enrollRequest(t, NewArtemisEnrollHandler(&fakeEnrollment{err: artemis.ErrEnrollRefused}), http.MethodPost, "/api/public/artemis/control", `{}`)
	if refused.Code != http.StatusForbidden {
		t.Errorf("refused control: %d", refused.Code)
	}
}

func TestJunkDoesNotUseUpTheAgentsAllowance(t *testing.T) {
	h := NewArtemisEnrollHandler(&fakeEnrollment{err: artemis.ErrEnrollRefused})
	for i := 0; i < artemisControlPerMinute+1; i++ {
		body := `{}`
		if i%2 == 0 {
			body = `not json`
		}
		for _, path := range []string{ArtemisEnrollRoutes[0], "/api/public/artemis/control", "/api/public/artemis/hub-control"} {
			if got := enrollRequest(t, h, http.MethodPost, path, body); got.Code == http.StatusTooManyRequests {
				t.Fatalf("%s: junk request %d used up the allowance", path, i)
			}
		}
	}
	h.enrollment = &fakeEnrollment{}
	if got := enrollRequest(t, h, http.MethodPost, "/api/public/artemis/control", `{}`); got.Code != http.StatusOK {
		t.Errorf("an agent after the junk: %d", got.Code)
	}
}
