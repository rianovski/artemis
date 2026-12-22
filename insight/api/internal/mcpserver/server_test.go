package mcpserver

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"artemis-insight/internal/auth"
	"artemis-insight/internal/observability"
)

type fakeTokens map[string]identity

func (f fakeTokens) UserOfToken(_ context.Context, secret string) (*auth.User, *auth.Token, error) {
	id, ok := f[secret]
	if !ok {
		return nil, nil, auth.ErrBadToken
	}
	return id.user, id.token, nil
}

func someone(id int64, role, scope string) identity {
	return identity{user: &auth.User{ID: id, Username: fmt.Sprintf("user%d", id), Role: role},
		token: &auth.Token{ID: id, Scope: scope, ExpiresAt: time.Now().Add(time.Hour)}}
}

var people = fakeTokens{
	"reader": someone(1, auth.RoleAdmin, auth.ScopeRead),
	"writer": someone(2, auth.RoleOperator, auth.ScopeWrite),
	"viewer": someone(3, auth.RoleViewer, auth.ScopeWrite),
}

func endpoint(t *testing.T, obs http.HandlerFunc) *httptest.Server {
	t.Helper()
	s := &server{obs: obs, publicURL: "https://insight.example.com", usage: map[int64]*usage{}}
	srv := httptest.NewServer(s.handler(people))
	t.Cleanup(srv.Close)
	return srv
}

type bearer string

func (b bearer) RoundTrip(r *http.Request) (*http.Response, error) {
	r = r.Clone(r.Context())
	r.Header.Set("Authorization", "Bearer "+string(b))
	return http.DefaultTransport.RoundTrip(r)
}

func connect(t *testing.T, url, token string) *mcp.ClientSession {
	t.Helper()
	client := mcp.NewClient(&mcp.Implementation{Name: "test", Version: "1"}, nil)
	session, err := client.Connect(context.Background(), &mcp.StreamableClientTransport{Endpoint: url, HTTPClient: &http.Client{Transport: bearer(token)}}, nil)
	if err != nil {
		t.Fatalf("connect: %v", err)
	}
	t.Cleanup(func() { _ = session.Close() })
	return session
}

func call(t *testing.T, session *mcp.ClientSession, tool string, args map[string]any) (string, bool) {
	t.Helper()
	res, err := session.CallTool(context.Background(), &mcp.CallToolParams{Name: tool, Arguments: args})
	if err != nil {
		t.Fatalf("%s: %v", tool, err)
	}
	return res.Content[0].(*mcp.TextContent).Text, res.IsError
}

func toolNames(t *testing.T, session *mcp.ClientSession) map[string]bool {
	t.Helper()
	list, err := session.ListTools(context.Background(), nil)
	if err != nil {
		t.Fatal(err)
	}
	names := map[string]bool{}
	for _, tool := range list.Tools {
		names[tool.Name] = true
	}
	return names
}

func TestSignInIsRequired(t *testing.T) {
	srv := endpoint(t, func(http.ResponseWriter, *http.Request) { t.Error("the API was asked") })
	post := func(header map[string]string) int {
		req, _ := http.NewRequest("POST", srv.URL, strings.NewReader(`{"jsonrpc":"2.0","id":1,"method":"tools/list"}`))
		req.Header.Set("Content-Type", "application/json")
		req.Header.Set("Accept", "application/json, text/event-stream")
		for k, v := range header {
			req.Header.Set(k, v)
		}
		res, err := http.DefaultClient.Do(req)
		if err != nil {
			t.Fatal(err)
		}
		res.Body.Close()
		return res.StatusCode
	}
	for name, header := range map[string]map[string]string{
		"nothing": nil, "unknown token": {"Authorization": "Bearer nope"}, "a session cookie": {"Cookie": auth.CookieName + "=reader"},
	} {
		if code := post(header); code != 401 {
			t.Errorf("%s = %d, want 401", name, code)
		}
	}
	if code := post(map[string]string{"Authorization": "Bearer reader", "Origin": "https://evil.example"}); code != 403 {
		t.Errorf("another origin = %d, want 403", code)
	}
	if code := post(map[string]string{"Authorization": "Bearer reader", "Origin": "https://insight.example.com"}); code != 200 {
		t.Errorf("own origin = %d, want 200", code)
	}
}

func TestWriteToolsNeedScopeAndRole(t *testing.T) {
	srv := endpoint(t, func(w http.ResponseWriter, _ *http.Request) { t.Error("the API was asked") })
	for token, want := range map[string]bool{"reader": false, "viewer": false, "writer": true} {
		session := connect(t, srv.URL, token)
		names := toolNames(t, session)
		if !names["get_health"] {
			t.Errorf("%s has no get_health", token)
		}
		for _, name := range []string{"open_incident", "update_incident", "set_error_status"} {
			if names[name] != want {
				t.Errorf("%s: %s offered = %v, want %v", token, name, names[name], want)
			}
		}
		if !want {
			res, err := session.CallTool(context.Background(), &mcp.CallToolParams{Name: "open_incident",
				Arguments: map[string]any{"cluster": "c", "project": "p", "title": "x", "severity": "low"}})
			if err == nil && !res.IsError {
				t.Errorf("%s opened an incident", token)
			}
		}
	}
}

func TestToolsAskTheAPIAsTheOwner(t *testing.T) {
	var got []string
	var body string
	srv := endpoint(t, func(w http.ResponseWriter, r *http.Request) {
		u := (&auth.Service{}).UserOf(r)
		got = append(got, u.Username+" "+r.Method+" "+strings.TrimPrefix(r.URL.Path, observability.Path)+"?"+r.URL.RawQuery)
		b, _ := io.ReadAll(r.Body)
		body = string(b)
		_, _ = w.Write([]byte(`{"lines":[{"message":"boom","trace_id":""}]}`))
	})
	session := connect(t, srv.URL, "writer")
	text, bad := call(t, session, "search_logs", map[string]any{"cluster": "k3s", "project": "shop", "range": "6h", "service": "pay ments", "level": "error"})
	if bad || got[0] != "user2 GET /logs?cluster=k3s&level=error&project=shop&range=6h&service=pay+ments" {
		t.Fatalf("asked %q, answer %s", got, text)
	}
	var out struct {
		OpenIn string `json:"open_in_artemis"`
		Data   struct{ Lines []map[string]any }
	}
	if err := json.Unmarshal([]byte(text), &out); err != nil {
		t.Fatal(err)
	}
	if out.OpenIn != "https://insight.example.com/observability?range=6h&view=logs&ws=k3s%2Fshop" {
		t.Errorf("link = %s", out.OpenIn)
	}
	if len(out.Data.Lines) != 1 || out.Data.Lines[0]["message"] != "boom" || len(out.Data.Lines[0]) != 1 {
		t.Errorf("lines = %v", out.Data.Lines)
	}
	call(t, session, "update_incident", map[string]any{"cluster": "k3s", "project": "shop", "id": 7, "status": "resolved"})
	if got[1] != "user2 PATCH /incident?cluster=k3s&id=7&project=shop" || body != `{"status":"resolved"}` {
		t.Errorf("asked %q with %s", got[1], body)
	}
}

func TestErrorsReachTheAssistant(t *testing.T) {
	srv := endpoint(t, func(w http.ResponseWriter, r *http.Request) {
		switch strings.TrimPrefix(r.URL.Path, observability.Path+"/") {
		case "traces":
			panic("a page broke")
		case "slos":
			w.WriteHeader(http.StatusBadGateway)
			_, _ = w.Write([]byte("<html>"))
		default:
			w.WriteHeader(http.StatusNotFound)
			_, _ = w.Write([]byte(`{"error":"workspace not found"}`))
		}
	})
	session := connect(t, srv.URL, "reader")
	ws := map[string]any{"cluster": "c", "project": "p"}
	for tool, want := range map[string]string{"get_health": "list_workspaces", "search_traces": "could not read", "list_slos": "502"} {
		if text, bad := call(t, session, tool, ws); !bad || !strings.Contains(text, want) {
			t.Errorf("%s = %v %q, want an error with %q", tool, bad, text, want)
		}
	}
	if text, bad := call(t, session, "get_service", ws); !bad {
		t.Errorf("a missing service was accepted: %s", text)
	}
}

// The page is keyed by the exact message, which the assistant only sees redacted.
func TestErrorDetailUsesTheExactMessage(t *testing.T) {
	message := "login failed password=hunter2 " + strings.Repeat("x", 5000)
	srv := endpoint(t, func(w http.ResponseWriter, r *http.Request) {
		if strings.HasSuffix(r.URL.Path, "/errors") {
			_ = json.NewEncoder(w).Encode(map[string]any{"issues": []any{map[string]any{"id": "e1", "service": "api", "operation": "GET /", "message": message, "http_status": "500"}}})
			return
		}
		q := r.URL.Query()
		if !strings.HasSuffix(r.URL.Path, "/issue") || q.Get("message") != message || q.Get("status") != "500" || q.Get("service") != "api" {
			t.Errorf("asked %s", r.URL)
		}
		_, _ = w.Write([]byte(`{"detail":{}}`))
	})
	session := connect(t, srv.URL, "reader")
	args := map[string]any{"cluster": "c", "project": "p", "id": "e1"}
	if text, _ := call(t, session, "list_errors", map[string]any{"cluster": "c", "project": "p"}); strings.Contains(text, "hunter2") {
		t.Error("the password was passed on")
	}
	if text, bad := call(t, session, "get_error", args); bad {
		t.Error(text)
	}
	args["id"] = "other"
	if _, bad := call(t, session, "get_error", args); !bad {
		t.Error("an unknown error was found")
	}
}

func TestWaitsForPartsStillBeingRead(t *testing.T) {
	asked := 0
	s := &server{wait: time.Minute, usage: map[int64]*usage{}, obs: http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		asked++
		_, _ = fmt.Fprintf(w, `{"pending":%v}`, asked == 1)
	})}
	if _, partial, err := s.ask(context.Background(), apiCall{page: "health"}); err != nil || partial || asked != 2 {
		t.Errorf("asked %d, partial %v, %v", asked, partial, err)
	}
	asked, s.wait = 0, 0
	if _, partial, _ := s.ask(context.Background(), apiCall{page: "health"}); !partial || asked != 1 {
		t.Errorf("asked %d, partial %v", asked, partial)
	}
}

func TestLimitsPerToken(t *testing.T) {
	s := &server{usage: map[int64]*usage{}}
	now := time.Now()
	var last func()
	for range maxCallsPerToken {
		done, err := s.begin(1, now)
		if err != nil {
			t.Fatal(err)
		}
		last = done
	}
	if _, err := s.begin(1, now); err == nil {
		t.Error("one call too many ran at once")
	}
	if _, err := s.begin(2, now); err != nil {
		t.Error("another token was held back")
	}
	last()
	for range maxCallsPerMinute - maxCallsPerToken {
		done, err := s.begin(1, now)
		if err != nil {
			t.Fatal(err)
		}
		done()
	}
	if _, err := s.begin(1, now); err == nil {
		t.Error("no limit per minute")
	}
	if _, err := s.begin(1, now.Add(time.Minute)); err != nil {
		t.Error("the minute did not end")
	}
}

func TestTurnedOff(t *testing.T) {
	if New(people, nil, func(name string) string { return map[string]string{"ARTEMIS_MCP": "false"}[name] }) != nil {
		t.Error("ARTEMIS_MCP=false still serves")
	}
}
