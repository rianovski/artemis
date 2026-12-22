package auth

import (
	"context"
	"database/sql"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"strconv"
	"strings"
	"testing"

	_ "github.com/jackc/pgx/v5/stdlib"

	"artemis-insight/internal/observability"
)

// testServer needs ARTEMIS_TEST_DATABASE_URL (a database it may wipe).
func testServer(t *testing.T) (*Service, http.Handler, *sql.DB) {
	t.Helper()
	dsn := os.Getenv("ARTEMIS_TEST_DATABASE_URL")
	if dsn == "" {
		t.Skip("ARTEMIS_TEST_DATABASE_URL not set")
	}
	db, err := sql.Open("pgx", dsn)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { db.Close() })
	ctx := context.Background()
	if _, err := db.ExecContext(ctx, "DROP SCHEMA IF EXISTS insight, observability CASCADE"); err != nil {
		t.Fatal(err)
	}
	if err := observability.Migrate(ctx, db); err != nil {
		t.Fatal(err)
	}
	if err := Migrate(ctx, db); err != nil {
		t.Fatal(err)
	}
	svc := New(db, Config{SessionTTL: 3600e9, PasswordLogin: true, AdminUsername: "Root", AdminPassword: "correct-horse-1", CookieInsecure: true})
	if err := svc.Bootstrap(ctx); err != nil {
		t.Fatal(err)
	}
	mux := http.NewServeMux()
	svc.Register(mux)
	mux.HandleFunc("GET /caller", func(w http.ResponseWriter, r *http.Request) { writeJSON(w, 200, svc.Caller(r)) })
	return svc, CSRF(mux), db
}

type client struct {
	t      *testing.T
	h      http.Handler
	cookie *http.Cookie
}

func (c *client) do(method, path, body string, csrf bool) (int, map[string]any) {
	c.t.Helper()
	req := httptest.NewRequest(method, path, strings.NewReader(body))
	req.Header.Set("Content-Type", "application/json")
	if csrf {
		req.Header.Set(HeaderCSRF, "1")
	}
	if c.cookie != nil {
		req.AddCookie(c.cookie)
	}
	rec := httptest.NewRecorder()
	c.h.ServeHTTP(rec, req)
	for _, ck := range rec.Result().Cookies() {
		if ck.Name == CookieName {
			c.cookie = ck
		}
	}
	var out map[string]any
	_ = json.Unmarshal(rec.Body.Bytes(), &out)
	return rec.Code, out
}

func TestPasswordSignInSessionsAndRoles(t *testing.T) {
	_, h, _ := testServer(t)
	admin := &client{t: t, h: h}
	if code, _ := admin.do("GET", "/api/auth/me", "", false); code != 401 {
		t.Fatalf("me before sign-in = %d", code)
	}
	if code, _ := admin.do("POST", "/api/auth/login", `{"username":"root","password":"wrong-password"}`, true); code != 401 {
		t.Fatalf("wrong password = %d", code)
	}
	if code, out := admin.do("POST", "/api/auth/login", `{"username":"ROOT","password":"correct-horse-1"}`, true); code != 200 || admin.cookie == nil {
		t.Fatalf("login = %d %v", code, out)
	}
	if code, out := admin.do("GET", "/api/auth/me", "", false); code != 200 || out["user"].(map[string]any)["role"] != "admin" {
		t.Fatalf("me = %d %v", code, out)
	}
	// Without the CSRF header a cookie request cannot change anything.
	if code, _ := admin.do("POST", "/api/admin/teams", `{"name":"SRE"}`, false); code != 403 {
		t.Fatalf("team without csrf = %d", code)
	}
	code, team := admin.do("POST", "/api/admin/teams", `{"name":"SRE"}`, true)
	if code != 201 {
		t.Fatalf("team = %d %v", code, team)
	}
	teamID := int(team["id"].(float64))
	if code, out := admin.do("POST", "/api/admin/users", `{"username":"ana","password":"another-pass-1","role":"operator","teams":["`+itoa(teamID)+`"]}`, true); code != 201 {
		t.Fatalf("create user = %d %v", code, out)
	}
	if code, _ := admin.do("POST", "/api/admin/users", `{"username":"ana","password":"another-pass-1"}`, true); code != 409 {
		t.Fatalf("duplicate user = %d", code)
	}

	ana := &client{t: t, h: h}
	if code, _ := ana.do("POST", "/api/auth/login", `{"username":"ana","password":"another-pass-1"}`, true); code != 200 {
		t.Fatalf("ana login = %d", code)
	}
	if code, caller := ana.do("GET", "/caller", "", false); code != 200 || caller["Role"] != "staff" || caller["Teams"].([]any)[0] != itoa(teamID) || caller["SIEM"] != false {
		t.Fatalf("caller = %v", caller)
	}
	if code, _ := ana.do("GET", "/api/admin/users", "", false); code != 403 {
		t.Fatalf("operator reads users = %d", code)
	}
	if code, _ := ana.do("POST", "/api/auth/logout", "", true); code != 200 {
		t.Fatalf("logout = %d", code)
	}
	ana.cookie = nil
	if code, _ := ana.do("GET", "/api/auth/me", "", false); code != 401 {
		t.Fatalf("me after logout = %d", code)
	}
	if code, _ := admin.do("PATCH", "/api/admin/users/1", `{"role":"viewer"}`, true); code != 400 {
		t.Fatalf("demoting yourself = %d", code)
	}
}

func TestSignInIsRateLimited(t *testing.T) {
	_, h, _ := testServer(t)
	c := &client{t: t, h: h}
	for i := 0; i < 5; i++ {
		c.do("POST", "/api/auth/login", `{"username":"root","password":"nope-nope-nope"}`, true)
	}
	if code, _ := c.do("POST", "/api/auth/login", `{"username":"root","password":"correct-horse-1"}`, true); code != 429 {
		t.Fatalf("sixth attempt = %d", code)
	}
}

func TestProjectAccessOpensPairs(t *testing.T) {
	_, h, db := testServer(t)
	ctx := context.Background()
	var ws, pid int64
	if err := db.QueryRowContext(ctx, `INSERT INTO observability.observability_workspaces (slug, name, created_by) VALUES ('acme', 'Acme', 'test') RETURNING id`).Scan(&ws); err != nil {
		t.Fatal(err)
	}
	if err := db.QueryRowContext(ctx, `INSERT INTO observability.observability_projects (workspace_id, kind, name, cluster, project, created_by)
		VALUES ($1, 'agent', 'Shop', 'prod-k3s', 'shop', 'test') RETURNING id`, ws).Scan(&pid); err != nil {
		t.Fatal(err)
	}
	admin := &client{t: t, h: h}
	admin.do("POST", "/api/auth/login", `{"username":"root","password":"correct-horse-1"}`, true)
	_, _ = admin.do("POST", "/api/admin/users", `{"username":"vic","password":"viewer-pass-1"}`, true)
	if code, out := admin.do("POST", "/api/project-access/"+itoa(int(pid)), `{"principal_type":"user","principal_id":2}`, true); code != 200 {
		t.Fatalf("grant = %d %v", code, out)
	}
	vic := &client{t: t, h: h}
	vic.do("POST", "/api/auth/login", `{"username":"vic","password":"viewer-pass-1"}`, true)
	if _, caller := vic.do("GET", "/caller", "", false); caller["Role"] != "guest" || caller["Projects"].([]any)[0] != "prod-k3s/shop" {
		t.Fatalf("caller = %v", caller)
	}
}

func TestSafeReturn(t *testing.T) {
	for in, want := range map[string]string{"/x?y=1": "/x?y=1", "//evil.com": "/", "https://evil.com": "/", "/\\evil": "/", "": "/",
		"/\t/evil.com": "/", "/\n/evil.com": "/", "/a\\b": "/", "/": "/"} {
		if got := safeReturn(in); got != want {
			t.Errorf("safeReturn(%q) = %q", in, got)
		}
	}
}

func itoa(i int) string { return strconv.Itoa(i) }
