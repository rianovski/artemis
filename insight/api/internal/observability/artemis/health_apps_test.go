package artemis

import (
	"context"
	"errors"
	"strings"
	"testing"
	"time"
)

// appLoki answers for the web apps of webLoki and one phone app; mobileOnly
// leaves the web apps out and counts the queries.
type appLoki struct {
	webLoki
	noWeb   bool
	queries int
	fail    string
}

func (f *appLoki) LokiVector(ctx context.Context, q string, at time.Time) ([]Sample, error) {
	f.queries++
	if f.fail != "" && strings.Contains(q, f.fail) {
		return nil, errors.New("store down")
	}
	if strings.Contains(q, `source="mobile"`) {
		v := 200.0
		switch {
		case strings.Contains(q, `kind="crash"`):
			v = 12
		case strings.Contains(q, `kind="anr"`):
			v = 1
		}
		return []Sample{{Labels: map[string]string{"service_name": "phone"}, Value: v}}, nil
	}
	if f.noWeb {
		return nil, nil
	}
	return f.webLoki.LokiVector(ctx, q, at)
}

func TestAppChecks(t *testing.T) {
	w := Workspace{Cluster: "c", Project: "p"}
	got, err := NewService(&appLoki{}).AppChecks(context.Background(), w)
	if err != nil || len(got) != 4 {
		t.Fatalf("checks = %+v, %v", got, err)
	}
	if c := got[0]; c.App != "phone" || !c.Mobile || c.Sessions != 200 || c.Crashed != 12 || c.Frozen != 1 {
		t.Errorf("phone = %+v", c)
	}
	if c := got[3]; c.App != "shop" || c.Mobile || c.Errors != 12 || c.LCPMillis == nil || *c.LCPMillis != 3100 || c.Loads != 80 {
		t.Errorf("shop = %+v", c)
	}
	none := &appLoki{noWeb: true}
	if got, err := NewService(none).AppChecks(context.Background(), w); err != nil || len(got) != 1 || none.queries != 4 {
		t.Errorf("without web apps = %+v, %v after %d queries", got, err, none.queries)
	}
	if _, err := NewService(&appLoki{fail: `kind="crash"`}).AppChecks(context.Background(), w); err == nil {
		t.Error("a failed query must not read as an app without crashes")
	}
}

func TestHealthApps(t *testing.T) {
	in := healthInputs()
	in.Apps = []AppCheck{
		{App: "shop", Sessions: 100, Failed: 30, Errors: 40, Loads: 90, LCPMillis: f64(5200)},
		{App: "fine", Sessions: 100, Failed: 4, Errors: 9, Loads: 90, LCPMillis: f64(3900)},
		{App: "quiet", Sessions: 5, Failed: 5, Errors: 5, Loads: 5, LCPMillis: f64(9000)},
		{App: "one person", Sessions: 30, Failed: 2, Errors: 2},
		{App: "phone", Mobile: true, Sessions: 200, Crashed: 12, Frozen: 1},
	}
	h := BuildHealth(in)
	if len(h.Issues) != 2 {
		t.Fatalf("issues = %+v", h.Issues)
	}
	reasons := map[string]string{}
	for _, s := range issueFor(t, h, "service", "shop").Signals {
		reasons[s.Reason] = s.Severity
	}
	if len(reasons) != 3 || reasons["web_failed_sessions"] != HealthCritical || reasons["web_error_sessions"] != HealthWarning || reasons["web_lcp"] != HealthWarning {
		t.Errorf("shop = %v", reasons)
	}
	phone := issueFor(t, h, "service", "phone").Signals
	if len(phone) != 1 || phone[0].Severity != HealthCritical || phone[0].View != "mobile" || phone[0].Title != "The app crashes in 6.0% of sessions" {
		t.Errorf("phone = %+v", phone)
	}
}
