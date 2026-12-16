package plugin

import (
	"context"
	"encoding/json"
	"encoding/pem"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/grafana/grafana-plugin-sdk-go/backend"
)

const testToken = "reader_secret_only_on_server_123456789"

type sender struct{ response *backend.CallResourceResponse }

func (s *sender) Send(response *backend.CallResourceResponse) error {
	s.response = response
	return nil
}

func configFor(endpoint string) Settings {
	return Settings{OrgID: 7, Projects: []ProjectConfig{
		{ID: "alpha", Label: "Store", Tenant: "tenant-a", Project: "store", QueryURL: endpoint, Roles: []string{"Viewer"}},
		{ID: "beta", Label: "Private", Tenant: "tenant-b", Project: "mobile", QueryURL: endpoint, Logins: []string{"owner"}},
	}}
}

func settingsFor(config Settings, ca string) backend.AppInstanceSettings {
	data, _ := json.Marshal(config)
	return backend.AppInstanceSettings{JSONData: data, DecryptedSecureJSONData: map[string]string{
		"rum:alpha": testToken, "rum:beta": testToken + "_beta", "ca:alpha": ca, "ca:beta": ca,
	}}
}

func fixture(t *testing.T, handler http.HandlerFunc) (*App, *httptest.Server) {
	t.Helper()
	server := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("X-Artemis-Tenant", "tenant-a")
		w.Header().Set("X-Artemis-Project", "store")
		handler(w, r)
	}))
	t.Cleanup(server.Close)
	ca := string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: server.Certificate().Raw}))
	instance, err := New(context.Background(), settingsFor(configFor(server.URL), ca))
	if err != nil {
		t.Fatal(err)
	}
	app := instance.(*App)
	t.Cleanup(app.Dispose)
	return app, server
}

func resource(path string) *backend.CallResourceRequest {
	return &backend.CallResourceRequest{Path: path, URL: "http://grafana.invalid/resources/" + path, Method: "GET",
		PluginContext: backend.PluginContext{OrgID: 7, PluginID: ID, User: &backend.User{Login: "reader", Role: "Viewer"}}}
}

func invoke(t *testing.T, ctx context.Context, app *App, request *backend.CallResourceRequest) *backend.CallResourceResponse {
	t.Helper()
	sent := &sender{}
	if err := app.CallResource(ctx, request, sent); err != nil {
		t.Fatal(err)
	}
	if sent.response == nil {
		t.Fatal("missing response")
	}
	if sent.response.Headers["Cache-Control"][0] != "no-store" {
		t.Fatal("response was cacheable")
	}
	return sent.response
}

func TestIdentityScopeAndServerOnlyCredentials(t *testing.T) {
	var calls atomic.Int32
	app, _ := fixture(t, func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		if r.Header.Get("Authorization") != "Bearer "+testToken || r.Header.Get("Cookie") != "" || r.Header.Get("X-Scope-OrgID") != "" || r.Header.Get("X-Grafana-User") != "" {
			t.Error("incoming identity/credentials crossed the adapter")
		}
		if r.URL.Path != "/api/v1/rum/explore/sessions" || r.URL.Query().Get("release") != "1.0" {
			t.Error("unexpected fixed upstream route")
		}
		w.Header().Set("Set-Cookie", "must-not-forward")
		w.Header().Set("Access-Control-Allow-Origin", "*")
		_, _ = w.Write([]byte(`{"sessions":[],"complete":true}`))
	})
	request := resource("projects/alpha/rum/explore/sessions")
	request.URL += "?release=1.0&limit=10"
	request.Headers = map[string][]string{"Authorization": {"Bearer attacker"}, "Cookie": {"browser=secret"}, "X-Scope-OrgID": {"tenant-b"}, "X-Grafana-User": {"owner"}}
	response := invoke(t, context.Background(), app, request)
	if response.Status != 200 || strings.Contains(string(response.Body), testToken) || response.Headers["Set-Cookie"] != nil || response.Headers["Access-Control-Allow-Origin"] != nil {
		t.Fatal("unsafe response")
	}
	projects := invoke(t, context.Background(), app, resource("projects"))
	if strings.Contains(string(projects.Body), "beta") || strings.Contains(string(projects.Body), "queryUrl") || strings.Contains(string(projects.Body), testToken) {
		t.Fatal("project listing leaked configuration")
	}
	for _, path := range []string{"projects/beta/rum/sessions", "projects/absent/rum/sessions"} {
		if invoke(t, context.Background(), app, resource(path)).Status != 404 {
			t.Fatal("project authorization")
		}
	}
	for _, mutate := range []func(*backend.CallResourceRequest){
		func(r *backend.CallResourceRequest) { r.PluginContext.OrgID = 8 },
		func(r *backend.CallResourceRequest) { r.PluginContext.PluginID = "another-app" },
		func(r *backend.CallResourceRequest) { r.PluginContext.User = nil },
		func(r *backend.CallResourceRequest) { r.PluginContext.User.Login = "" },
	} {
		bad := resource("projects/alpha/rum/sessions")
		mutate(bad)
		if invoke(t, context.Background(), app, bad).Status != 403 {
			t.Fatal("identity authorization")
		}
	}
	if calls.Load() != 1 {
		t.Fatal("rejected requests reached upstream")
	}
}

func TestPathsQueriesAndMethodsCannotExpandAccess(t *testing.T) {
	var calls atomic.Int32
	app, _ := fixture(t, func(w http.ResponseWriter, _ *http.Request) { calls.Add(1); _, _ = w.Write([]byte(`{}`)) })
	id := strings.Repeat("a", 32)
	for _, path := range []string{"projects/alpha/rum/../healthz", "projects/alpha/rum/sessions/" + id + "/replay", "projects/alpha/rum/symbols", "projects/alpha/rum/sessions/%2e%2e", "projects/alpha/rum//sessions", "//projects/alpha/rum/sessions", "projects/alpha/rum/sessions/" + id + "/events/extra"} {
		if invoke(t, context.Background(), app, resource(path)).Status == 200 {
			t.Fatalf("accepted path %s", path)
		}
	}
	for _, query := range []string{"?tenant=tenant-b", "?project=mobile", "?url=https://evil.invalid", "?limit=1&limit=2", "?after=%00", "?after=" + strings.Repeat("a", 257), "?after=%zz", "?limit=1;tenant=other"} {
		r := resource("projects/alpha/rum/sessions")
		r.URL += query
		if invoke(t, context.Background(), app, r).Status != 400 {
			t.Fatal("accepted query")
		}
	}
	for _, method := range []string{"POST", "DELETE", "PUT", "OPTIONS"} {
		r := resource("projects/alpha/rum/sessions/" + id)
		r.Method = method
		if invoke(t, context.Background(), app, r).Status != 405 {
			t.Fatal("accepted mutation")
		}
	}
	r := resource("projects/alpha/rum/sessions")
	r.Body = []byte(`{"tenant":"other"}`)
	if invoke(t, context.Background(), app, r).Status != 405 || calls.Load() != 0 {
		t.Fatal("body or rejected request forwarded")
	}
}

func TestErrorRoutesUseCanonicalCollectorPaths(t *testing.T) {
	id := strings.Repeat("c", 64)
	for _, suffix := range []string{"", "/sessions", "/releases"} {
		app, _ := fixture(t, func(w http.ResponseWriter, r *http.Request) {
			if r.URL.Path != "/api/v1/rum/explore/error-groups/"+id+suffix {
				t.Error("group detail did not reach the canonical collector path")
			}
			_, _ = w.Write([]byte(`{}`))
		})
		if invoke(t, context.Background(), app, resource("projects/alpha/rum/error-groups/"+id+suffix)).Status != 200 {
			t.Fatal("group route failed")
		}
	}
}

func TestTLSAndRedirectsFailClosed(t *testing.T) {
	var redirected atomic.Int32
	other := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { redirected.Add(1) }))
	defer other.Close()
	app, server := fixture(t, func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Location", other.URL)
		w.WriteHeader(302)
	})
	if invoke(t, context.Background(), app, resource("projects/alpha/rum/sessions")).Status != 502 || redirected.Load() != 0 {
		t.Fatal("redirect forwarded credentials")
	}
	ca := string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: server.Certificate().Raw}))
	for _, settings := range []backend.AppInstanceSettings{
		settingsFor(configFor(server.URL), ""),
		settingsFor(configFor(strings.Replace(server.URL, "127.0.0.1", "localhost", 1)), ca),
	} {
		instance, err := New(context.Background(), settings)
		if err != nil {
			t.Fatal(err)
		}
		a := instance.(*App)
		if invoke(t, context.Background(), a, resource("projects/alpha/rum/sessions")).Status != 502 {
			t.Error("TLS trust or hostname not enforced")
		}
		a.Dispose()
	}
}

func TestResponseBoundsScopeAndErrors(t *testing.T) {
	for _, scenario := range []string{"oversize", "stream-oversize", "malformed", "encoding", "wrong-tenant", "wrong-project", "upstream-secret"} {
		t.Run(scenario, func(t *testing.T) {
			app, _ := fixture(t, func(w http.ResponseWriter, _ *http.Request) {
				switch scenario {
				case "oversize":
					w.Header().Set("Content-Length", "4194305")
				case "stream-oversize":
					w.(http.Flusher).Flush()
					_, _ = w.Write([]byte(`"` + strings.Repeat("x", maxResponse) + `"`))
					return
				case "malformed":
					_, _ = w.Write([]byte(`{"unfinished":`))
					return
				case "encoding":
					w.Header().Set("Content-Encoding", "gzip")
				case "wrong-tenant":
					w.Header().Set("X-Artemis-Tenant", "tenant-b")
				case "wrong-project":
					w.Header().Set("X-Artemis-Project", "mobile")
				case "upstream-secret":
					w.WriteHeader(401)
					_, _ = w.Write([]byte(testToken))
					return
				}
				_, _ = w.Write([]byte(`{}`))
			})
			response := invoke(t, context.Background(), app, resource("projects/alpha/rum/sessions"))
			if response.Status != 502 || strings.Contains(string(response.Body), testToken) {
				t.Fatal("unsafe upstream response forwarded")
			}
		})
	}
}

func TestAdmissionAndCancellationHoldWorkUntilHTTPReturns(t *testing.T) {
	started := make(chan struct{}, 4)
	app, _ := fixture(t, func(w http.ResponseWriter, r *http.Request) { started <- struct{}{}; <-r.Context().Done() })
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	done := make(chan *backend.CallResourceResponse, 4)
	for range 4 {
		go func() { done <- invoke(t, ctx, app, resource("projects/alpha/rum/sessions")) }()
	}
	for range 4 {
		select {
		case <-started:
		case <-time.After(5 * time.Second):
			t.Fatal("requests did not start")
		}
	}
	if invoke(t, context.Background(), app, resource("projects/alpha/rum/sessions")).Status != 429 {
		t.Fatal("project admission exceeded")
	}
	cancel()
	for range 4 {
		select {
		case response := <-done:
			if response.Status != 502 {
				t.Error("unexpected cancellation response")
			}
		case <-time.After(5 * time.Second):
			t.Fatal("canceled HTTP remained live")
		}
	}
	if len(app.slots) != 0 || len(app.projects["alpha"].slots) != 0 {
		t.Fatal("admission leaked")
	}
}

func TestConfigurationRejectsUntrustedDestinationsAndImplicitAccess(t *testing.T) {
	for _, endpoint := range []string{"http://collector.example", "https://u:p@collector.example", "https://collector.example/path", "https://collector.example?token=x", "https://collector.example#fragment", "file:///tmp/secret", "https://collector.example/%2f"} {
		if _, err := New(context.Background(), settingsFor(configFor(endpoint), "")); err == nil {
			t.Fatalf("accepted endpoint %s", endpoint)
		}
	}
	for _, mutate := range []func(*Settings){
		func(c *Settings) { c.OrgID = 0 },
		func(c *Settings) { c.Projects[0].Roles = nil },
		func(c *Settings) { c.Projects[0].Roles = []string{"*"} },
		func(c *Settings) { c.Projects[1].ID = "alpha" },
	} {
		c := configFor("https://collector.example")
		mutate(&c)
		if _, err := New(context.Background(), settingsFor(c, "")); err == nil {
			t.Fatal("accepted unbounded/implicit access")
		}
	}
	settings := settingsFor(configFor("https://collector.example"), "")
	delete(settings.DecryptedSecureJSONData, "rum:alpha")
	if _, err := New(context.Background(), settings); err == nil {
		t.Fatal("accepted absent reader key")
	}
}

func TestHealthChecksOnlyGrantedReadersAndVerifiesScope(t *testing.T) {
	var calls atomic.Int32
	var wrongScope atomic.Bool
	app, _ := fixture(t, func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		if r.URL.Path != "/api/v1/rum/sessions" || r.URL.Query().Get("limit") != "1" {
			t.Error("health check did not use a bounded read")
		}
		if wrongScope.Load() {
			w.Header().Set("X-Artemis-Project", "mobile")
		}
		_, _ = w.Write([]byte(`{"sessions":[]}`))
	})
	request := &backend.CheckHealthRequest{PluginContext: resource("projects").PluginContext}
	response, err := app.CheckHealth(context.Background(), request)
	if err != nil || response.Status != backend.HealthStatusOk || calls.Load() != 1 {
		t.Fatal("health did not check exactly the granted reader")
	}
	wrongScope.Store(true)
	response, _ = app.CheckHealth(context.Background(), request)
	if response.Status != backend.HealthStatusError {
		t.Fatal("wrong-scope reader passed health")
	}
	request.PluginContext.OrgID = 8
	response, _ = app.CheckHealth(context.Background(), request)
	if response.Status != backend.HealthStatusError || calls.Load() != 2 {
		t.Fatal("health bypassed organization grants")
	}
}
