package auth

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"testing"
	"time"
)

// fakeIDP is an OpenID provider that signs anyone in as the given claims.
func fakeIDP(t *testing.T, claims map[string]any) (*httptest.Server, *string) {
	t.Helper()
	var nonce string
	var srv *httptest.Server
	srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/.well-known/openid-configuration":
			_ = json.NewEncoder(w).Encode(map[string]string{"issuer": srv.URL, "authorization_endpoint": srv.URL + "/authorize", "token_endpoint": srv.URL + "/token"})
		case "/token":
			_ = r.ParseForm()
			if r.Form.Get("code") != "good-code" || r.Form.Get("client_secret") != "s3cret" || r.Form.Get("code_verifier") == "" {
				w.WriteHeader(400)
				return
			}
			c := map[string]any{"iss": srv.URL, "aud": "insight", "exp": time.Now().Add(time.Minute).Unix(), "nonce": nonce}
			for k, v := range claims {
				c[k] = v
			}
			payload, _ := json.Marshal(c)
			tok := "e30." + base64.RawURLEncoding.EncodeToString(payload) + ".sig"
			_ = json.NewEncoder(w).Encode(map[string]string{"id_token": tok})
		}
	}))
	t.Cleanup(srv.Close)
	return srv, &nonce
}

func TestOIDCSignInCreatesAndLinksUsers(t *testing.T) {
	svc, _, db := testServer(t)
	idp, nonce := fakeIDP(t, map[string]any{"sub": "u-1", "email": "Boss@Example.com", "name": "The Boss"})
	svc.cfg.PublicURL = "http://insight.test"
	svc.cfg.OIDC = OIDCConfig{Issuer: idp.URL, ClientID: "insight", ClientSecret: "s3cret", Name: "Example SSO",
		Scopes: []string{"openid"}, AdminEmails: []string{"boss@example.com"}, DefaultRole: RoleViewer, AutoCreate: true}
	mux := http.NewServeMux()
	svc.Register(mux)

	start := httptest.NewRecorder()
	mux.ServeHTTP(start, httptest.NewRequest("GET", "/api/auth/oidc/start?return=/monitoring", nil))
	loc, _ := url.Parse(start.Header().Get("Location"))
	if start.Code != 302 || !strings.HasPrefix(loc.String(), idp.URL+"/authorize") || loc.Query().Get("code_challenge_method") != "S256" {
		t.Fatalf("start = %d %s", start.Code, loc)
	}
	*nonce = loc.Query().Get("nonce")

	cb := callback(mux, start)
	if cb.Code != 302 || cb.Header().Get("Location") != "/monitoring" {
		t.Fatalf("callback = %d %s", cb.Code, cb.Header().Get("Location"))
	}
	var role, email string
	if err := db.QueryRowContext(context.Background(), "SELECT role, email FROM insight.users WHERE oidc_subject = $1", idp.URL+"|u-1").Scan(&role, &email); err != nil || role != RoleAdmin || email != "boss@example.com" {
		t.Fatalf("user = %s %s %v", role, email, err)
	}
	// The state is single-use.
	again := callback(mux, start)
	if !strings.Contains(again.Header().Get("Location"), "error=sso_expired") {
		t.Fatalf("replayed state = %s", again.Header().Get("Location"))
	}
}

func TestOIDCRejectsAWrongNonce(t *testing.T) {
	svc, _, _ := testServer(t)
	idp, nonce := fakeIDP(t, map[string]any{"sub": "u-2"})
	svc.cfg.PublicURL = "http://insight.test"
	svc.cfg.OIDC = OIDCConfig{Issuer: idp.URL, ClientID: "insight", ClientSecret: "s3cret", Scopes: []string{"openid"}, DefaultRole: RoleViewer, AutoCreate: true}
	mux := http.NewServeMux()
	svc.Register(mux)
	start := httptest.NewRecorder()
	mux.ServeHTTP(start, httptest.NewRequest("GET", "/api/auth/oidc/start", nil))
	*nonce = "someone-elses-nonce"
	cb := callback(mux, start)
	if !strings.Contains(cb.Header().Get("Location"), "error=sso_invalid") {
		t.Fatalf("callback = %s", cb.Header().Get("Location"))
	}
}

// callback goes back to the app as the browser that got start.
func callback(mux http.Handler, start *httptest.ResponseRecorder) *httptest.ResponseRecorder {
	loc, _ := url.Parse(start.Header().Get("Location"))
	req := httptest.NewRequest("GET", "/api/auth/oidc/callback?code=good-code&state="+loc.Query().Get("state"), nil)
	for _, c := range start.Result().Cookies() {
		req.AddCookie(c)
	}
	rec := httptest.NewRecorder()
	mux.ServeHTTP(rec, req)
	return rec
}

func TestOIDCOnlyFinishesInTheBrowserThatStarted(t *testing.T) {
	svc, _, _ := testServer(t)
	idp, nonce := fakeIDP(t, map[string]any{"sub": "u-3"})
	svc.cfg.PublicURL = "http://insight.test"
	svc.cfg.OIDC = OIDCConfig{Issuer: idp.URL, ClientID: "insight", ClientSecret: "s3cret", Scopes: []string{"openid"}, DefaultRole: RoleViewer, AutoCreate: true}
	mux := http.NewServeMux()
	svc.Register(mux)
	start := httptest.NewRecorder()
	mux.ServeHTTP(start, httptest.NewRequest("GET", "/api/auth/oidc/start", nil))
	loc, _ := url.Parse(start.Header().Get("Location"))
	*nonce = loc.Query().Get("nonce")
	other := httptest.NewRecorder()
	mux.ServeHTTP(other, httptest.NewRequest("GET", "/api/auth/oidc/callback?code=good-code&state="+loc.Query().Get("state"), nil))
	if !strings.Contains(other.Header().Get("Location"), "error=sso_expired") || len(other.Result().Cookies()) != 0 {
		t.Fatalf("another browser finished the sign-in: %v", other.Header())
	}
	if cb := callback(mux, start); cb.Header().Get("Location") != "/" {
		t.Fatalf("callback = %s", cb.Header().Get("Location"))
	}
}

func TestOIDCAnUnprovenEmailOpensNothing(t *testing.T) {
	svc, _, db := testServer(t)
	ctx := context.Background()
	svc.cfg.OIDC = OIDCConfig{Issuer: "https://idp.test", AdminEmails: []string{"boss@example.com"}, DefaultRole: RoleViewer, AutoCreate: true}
	if _, err := db.ExecContext(ctx, "UPDATE insight.users SET email = 'boss@example.com' WHERE username = 'root'"); err != nil {
		t.Fatal(err)
	}
	for i, refused := range []any{false, "false"} {
		id, err := svc.oidcUser(ctx, idClaims{Subject: "x" + string(rune('0'+i)), Email: "boss@example.com", Verified: refused})
		if err != nil {
			t.Fatal(err)
		}
		if u, _ := svc.loadUser(ctx, "WHERE u.id = $1", id); u.Username == "root" || u.Role != RoleViewer {
			t.Fatalf("an unproven address signed in as %+v", u)
		}
	}
	// Providers that do not send the claim keep linking by email.
	id, err := svc.oidcUser(ctx, idClaims{Subject: "y", Email: "boss@example.com"})
	if u, _ := svc.loadUser(ctx, "WHERE u.id = $1", id); err != nil || u.Username != "root" {
		t.Fatalf("no link by email: %+v %v", u, err)
	}
}
