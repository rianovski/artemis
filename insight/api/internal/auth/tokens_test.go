package auth

import (
	"context"
	"errors"
	"net/http/httptest"
	"strconv"
	"strings"
	"testing"
	"time"
)

func TestAccessTokens(t *testing.T) {
	svc, h, db := testServer(t)
	svc.cfg.MCP = true
	ctx := context.Background()
	admin := &client{t: t, h: h}
	admin.do("POST", "/api/auth/login", `{"username":"root","password":"correct-horse-1"}`, true)
	_, made := admin.do("POST", "/api/admin/users", `{"username":"vera","password":"viewer-pass-1","role":"viewer","active":true}`, true)
	vera := &client{t: t, h: h}
	if code, out := vera.do("POST", "/api/auth/login", `{"username":"vera","password":"viewer-pass-1"}`, true); code != 200 {
		t.Fatalf("login = %d %v (made %v)", code, out, made)
	}
	mint := func(c *client, scope string) string {
		t.Helper()
		code, out := c.do("POST", "/api/auth/tokens", `{"name":"laptop","scope":"`+scope+`","days":30}`, true)
		if code != 201 {
			t.Fatalf("make token = %d %v", code, out)
		}
		return out["secret"].(string)
	}
	valid := func(secret string) bool {
		_, _, err := svc.UserOfToken(ctx, secret)
		if err != nil && !errors.Is(err, ErrBadToken) {
			t.Fatal(err)
		}
		return err == nil
	}

	for body, want := range map[string]int{
		`{"name":"","scope":"read","days":30}`: 400, `{"name":"x","scope":"admin","days":30}`: 400,
		`{"name":"x","scope":"read","days":0}`: 400, `{"name":"x","scope":"read","days":91}`: 400, `{"name":"x","scope":"write","days":30}`: 403,
	} {
		if code, _ := vera.do("POST", "/api/auth/tokens", body, true); code != want {
			t.Errorf("%s = %d, want %d", body, code, want)
		}
	}
	if code, _ := vera.do("POST", "/api/auth/tokens", `{"name":"x","scope":"read","days":30}`, false); code != 403 {
		t.Errorf("without the CSRF header = %d", code)
	}

	secret := mint(vera, "read")
	u, tok, err := svc.UserOfToken(ctx, secret)
	if err != nil || u.Username != "vera" || tok.Scope != ScopeRead || !strings.HasPrefix(secret, TokenPrefix) {
		t.Fatalf("%v %v %v", u, tok, err)
	}
	var kept int
	if err := db.QueryRow("SELECT count(*) FROM insight.api_tokens WHERE position($1 in encode(token_hash, 'escape')) > 0", secret).Scan(&kept); err != nil || kept != 0 {
		t.Errorf("the secret itself is stored (%d, %v)", kept, err)
	}

	// A token opens MCP only, and a session token does not open MCP.
	req := httptest.NewRequest("GET", "/api/auth/me", nil)
	req.Header.Set("Authorization", "Bearer "+secret)
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	if rec.Code != 401 {
		t.Errorf("a token opened the web API: %d", rec.Code)
	}
	if valid(vera.cookie.Value) {
		t.Error("a session opened MCP")
	}

	// The list never holds the secret, and nobody sees or revokes another's.
	_, out := vera.do("GET", "/api/auth/tokens", "", false)
	row := out["tokens"].([]any)[0].(map[string]any)
	if _, leaked := row["secret"]; leaked || row["last_used_at"] == nil || out["can_write"] != false {
		t.Errorf("list = %v", out)
	}
	id := strconv.FormatInt(tok.ID, 10)
	if code, _ := admin.do("DELETE", "/api/auth/tokens/"+id, "", true); code != 404 {
		t.Errorf("another person's token = %d", code)
	}
	if code, _ := vera.do("DELETE", "/api/auth/tokens/"+id, "", true); code != 200 || valid(secret) {
		t.Errorf("revoke = %d, still valid %v", code, valid(secret))
	}

	secret = mint(vera, "read")
	if _, err := db.Exec("UPDATE insight.api_tokens SET expires_at = $1", time.Now().Add(-time.Second)); err != nil {
		t.Fatal(err)
	}
	if valid(secret) {
		t.Error("an expired token works")
	}

	secret = mint(vera, "read")
	if code, out := vera.do("POST", "/api/auth/password", `{"current":"viewer-pass-1","new":"viewer-pass-2"}`, true); code != 200 || valid(secret) {
		t.Errorf("after a new password: %d %v, still valid %v", code, out, valid(secret))
	}

	// Single sign-on only: the token follows their sign-ins.
	secret = mint(vera, "read")
	exec := func(query string) {
		t.Helper()
		if _, err := db.Exec(query, u.ID); err != nil {
			t.Fatal(err)
		}
	}
	var hash string
	if err := db.QueryRow("SELECT password_hash FROM insight.users WHERE id = $1", u.ID).Scan(&hash); err != nil {
		t.Fatal(err)
	}
	exec("UPDATE insight.users SET last_login_at = now() - interval '8 days' WHERE id = $1")
	if !valid(secret) {
		t.Error("a token of someone with a password stopped")
	}
	exec("UPDATE insight.users SET password_hash = NULL, oidc_subject = 'idp|vera' WHERE id = $1")
	if valid(secret) {
		t.Error("a token outlived single sign-on")
	}
	exec("UPDATE insight.users SET last_login_at = now() WHERE id = $1")
	if !valid(secret) {
		t.Error("signing in again did not bring the token back")
	}
	if _, err := db.Exec("UPDATE insight.users SET password_hash = $1 WHERE id = $2", hash, u.ID); err != nil {
		t.Fatal(err)
	}

	secret = mint(vera, "read")
	if code, out := admin.do("PATCH", "/api/admin/users/"+strconv.FormatInt(u.ID, 10), `{"active":false}`, true); code != 200 || valid(secret) {
		t.Errorf("after disabling: %d %v, still valid %v", code, out, valid(secret))
	}

	for range maxTokensPerUser {
		mint(admin, "write")
	}
	if code, _ := admin.do("POST", "/api/auth/tokens", `{"name":"x","scope":"read","days":1}`, true); code != 409 {
		t.Errorf("one token too many = %d", code)
	}
	svc.cfg.MCP = false
	if code, _ := vera.do("POST", "/api/auth/tokens", `{"name":"x","scope":"read","days":1}`, true); code != 401 {
		t.Errorf("a disabled user = %d", code)
	}
	if code, _ := admin.do("POST", "/api/auth/tokens", `{"name":"x","scope":"read","days":1}`, true); code != 403 {
		t.Errorf("turned off = %d", code)
	}
}
