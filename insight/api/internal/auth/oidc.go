package auth

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"database/sql"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"time"
	"unicode"
)

// OIDCConfig turns on "Sign in with …" when Issuer, ClientID and
// ClientSecret are set. The ID token comes straight from the provider's
// token endpoint over TLS, so its issuer, audience, expiry and nonce are
// checked and TLS stands in for the signature (OpenID Connect Core 3.1.3.7).
type OIDCConfig struct {
	Issuer       string
	ClientID     string
	ClientSecret string
	Name         string   // button label, default "SSO"
	Scopes       []string // default openid profile email
	AdminEmails  []string // these emails sign in as administrators
	DefaultRole  string   // role of a person signing in the first time, default viewer
	AutoCreate   bool     // create users on first sign-in, default true
}

func oidcFromEnv(env func(string) string) OIDCConfig {
	c := OIDCConfig{
		Issuer:       strings.TrimRight(strings.TrimSpace(env("ARTEMIS_OIDC_ISSUER")), "/"),
		ClientID:     strings.TrimSpace(env("ARTEMIS_OIDC_CLIENT_ID")),
		ClientSecret: strings.TrimSpace(env("ARTEMIS_OIDC_CLIENT_SECRET")),
		Name:         strings.TrimSpace(env("ARTEMIS_OIDC_NAME")),
		DefaultRole:  strings.TrimSpace(env("ARTEMIS_OIDC_DEFAULT_ROLE")),
		AutoCreate:   strings.TrimSpace(env("ARTEMIS_OIDC_AUTO_CREATE")) != "false",
		Scopes:       strings.Fields(strings.ReplaceAll(env("ARTEMIS_OIDC_SCOPES"), ",", " ")),
	}
	for _, e := range strings.Split(env("ARTEMIS_OIDC_ADMIN_EMAILS"), ",") {
		if e = strings.ToLower(strings.TrimSpace(e)); e != "" {
			c.AdminEmails = append(c.AdminEmails, e)
		}
	}
	if c.Name == "" {
		c.Name = "SSO"
	}
	if len(c.Scopes) == 0 {
		c.Scopes = []string{"openid", "profile", "email"}
	}
	if !validRole(c.DefaultRole) {
		c.DefaultRole = RoleViewer
	}
	return c
}

// Enabled reports whether OIDC sign-in is configured.
func (c OIDCConfig) Enabled() bool { return c.Issuer != "" && c.ClientID != "" && c.ClientSecret != "" }

type oidcProvider struct {
	Issuer        string `json:"issuer"`
	Authorization string `json:"authorization_endpoint"`
	Token         string `json:"token_endpoint"`
}

var oidcMu sync.Mutex

func (s *Service) provider(ctx context.Context) (*oidcProvider, error) {
	oidcMu.Lock()
	defer oidcMu.Unlock()
	if s.oidcMeta != nil {
		return s.oidcMeta, nil
	}
	var p oidcProvider
	if err := getJSON(ctx, s.cfg.OIDC.Issuer+"/.well-known/openid-configuration", &p); err != nil {
		return nil, err
	}
	if strings.TrimRight(p.Issuer, "/") != s.cfg.OIDC.Issuer || p.Authorization == "" || p.Token == "" {
		return nil, errors.New("oidc: discovery document does not match the issuer")
	}
	s.oidcMeta = &p
	return &p, nil
}

var oidcClient = &http.Client{Timeout: 15 * time.Second}

func getJSON(ctx context.Context, u string, out any) error {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, u, nil)
	if err != nil {
		return err
	}
	res, err := oidcClient.Do(req)
	if err != nil {
		return err
	}
	defer res.Body.Close()
	if res.StatusCode != http.StatusOK {
		return fmt.Errorf("oidc: %s answered %d", u, res.StatusCode)
	}
	return json.NewDecoder(io.LimitReader(res.Body, 1<<20)).Decode(out)
}

func randomString(n int) string {
	b := make([]byte, n)
	_, _ = rand.Read(b)
	return base64.RawURLEncoding.EncodeToString(b)
}

func (s *Service) redirectURI() string { return s.cfg.PublicURL + "/api/auth/oidc/callback" }

// safeReturn keeps only same-site paths.
func safeReturn(p string) string {
	// Browsers drop tabs and line breaks from an address and read \ as /, so
	// neither may be anywhere in it.
	if strings.ContainsFunc(p, func(c rune) bool { return c == '\\' || unicode.IsControl(c) }) {
		return "/"
	}
	if len(p) == 0 || p[0] != '/' || (len(p) > 1 && (p[1] == '/' || p[1] == '\\')) {
		return "/"
	}
	return p
}

// GET /api/auth/oidc/start?return=/path
func (s *Service) oidcStart(w http.ResponseWriter, r *http.Request) {
	if !s.cfg.OIDC.Enabled() {
		http.NotFound(w, r)
		return
	}
	p, err := s.provider(r.Context())
	if err != nil {
		http.Redirect(w, r, "/login?error=sso_unavailable", http.StatusFound)
		return
	}
	state, nonce, verifier := randomString(stateBytes), randomString(24), randomString(32)
	if _, err := s.db.ExecContext(r.Context(), `DELETE FROM insight.oidc_states WHERE created_at < now() - interval '15 minutes'`); err != nil {
		writeError(w, http.StatusServiceUnavailable, "sign-in is unavailable")
		return
	}
	if _, err := s.db.ExecContext(r.Context(), "INSERT INTO insight.oidc_states (state, nonce, verifier, return_to) VALUES ($1, $2, $3, $4)",
		state, nonce, verifier, safeReturn(r.URL.Query().Get("return"))); err != nil {
		writeError(w, http.StatusServiceUnavailable, "sign-in is unavailable")
		return
	}
	// The browser that starts must be the one that comes back: otherwise a
	// link to a callback signs someone in as the person who sent it.
	http.SetCookie(w, s.stateCookie(state, state, int(stateTTL.Seconds())))
	challenge := sha256.Sum256([]byte(verifier))
	q := url.Values{
		"response_type":         {"code"},
		"client_id":             {s.cfg.OIDC.ClientID},
		"redirect_uri":          {s.redirectURI()},
		"scope":                 {strings.Join(s.cfg.OIDC.Scopes, " ")},
		"state":                 {state},
		"nonce":                 {nonce},
		"code_challenge":        {base64.RawURLEncoding.EncodeToString(challenge[:])},
		"code_challenge_method": {"S256"},
	}
	sep := "?"
	if strings.Contains(p.Authorization, "?") {
		sep = "&"
	}
	http.Redirect(w, r, p.Authorization+sep+q.Encode(), http.StatusFound)
}

const (
	stateBytes = 24
	stateTTL   = 15 * time.Minute
)

// stateCookie remembers a sign-in the browser started. Each has its own
// name, so two tabs can sign in at once.
func (s *Service) stateCookie(state, value string, maxAge int) *http.Cookie {
	return &http.Cookie{Name: "artemis_sso_" + state[:min(len(state), 12)], Value: value, Path: "/api/auth/oidc/", MaxAge: maxAge,
		HttpOnly: true, Secure: !s.cfg.CookieInsecure, SameSite: http.SameSiteLaxMode}
}

// startedHere reports whether this browser started the sign-in state names,
// and forgets it.
func (s *Service) startedHere(w http.ResponseWriter, r *http.Request, state string) bool {
	if len(state) != base64.RawURLEncoding.EncodedLen(stateBytes) {
		return false
	}
	c, err := r.Cookie(s.stateCookie(state, "", 0).Name)
	if err != nil || subtle.ConstantTimeCompare([]byte(c.Value), []byte(state)) != 1 {
		return false
	}
	http.SetCookie(w, s.stateCookie(state, "", -1))
	return true
}

type idClaims struct {
	Issuer   string          `json:"iss"`
	Subject  string          `json:"sub"`
	Audience json.RawMessage `json:"aud"`
	Expiry   int64           `json:"exp"`
	Nonce    string          `json:"nonce"`
	Email    string          `json:"email"`
	Name     string          `json:"name"`
	Username string          `json:"preferred_username"`
	Verified any             `json:"email_verified"` // true, "true", or absent
}

// emailRefused: the provider says the person has not shown that the address
// is theirs. Some providers (Entra ID) never say either way.
func (c idClaims) emailRefused() bool {
	switch v := c.Verified.(type) {
	case bool:
		return !v
	case string:
		return strings.EqualFold(v, "false")
	}
	return false
}

func (c idClaims) hasAudience(id string) bool {
	var one string
	if json.Unmarshal(c.Audience, &one) == nil {
		return one == id
	}
	var many []string
	if json.Unmarshal(c.Audience, &many) == nil {
		for _, a := range many {
			if a == id {
				return true
			}
		}
	}
	return false
}

func decodeIDToken(tok string) (idClaims, error) {
	var c idClaims
	parts := strings.Split(tok, ".")
	if len(parts) != 3 {
		return c, errors.New("oidc: malformed id_token")
	}
	raw, err := base64.RawURLEncoding.DecodeString(parts[1])
	if err != nil {
		return c, errors.New("oidc: malformed id_token")
	}
	return c, json.Unmarshal(raw, &c)
}

// GET /api/auth/oidc/callback?code=…&state=…
func (s *Service) oidcCallback(w http.ResponseWriter, r *http.Request) {
	fail := func(code string) { http.Redirect(w, r, "/login?error="+code, http.StatusFound) }
	if !s.cfg.OIDC.Enabled() {
		http.NotFound(w, r)
		return
	}
	ctx := r.Context()
	if !s.startedHere(w, r, r.URL.Query().Get("state")) {
		fail("sso_expired")
		return
	}
	var nonce, verifier, returnTo string
	err := s.db.QueryRowContext(ctx, `DELETE FROM insight.oidc_states WHERE state = $1 AND created_at > now() - interval '15 minutes'
		RETURNING nonce, verifier, return_to`, r.URL.Query().Get("state")).Scan(&nonce, &verifier, &returnTo)
	if err != nil {
		fail("sso_expired")
		return
	}
	if r.URL.Query().Get("error") != "" || r.URL.Query().Get("code") == "" {
		fail("sso_denied")
		return
	}
	p, err := s.provider(ctx)
	if err != nil {
		fail("sso_unavailable")
		return
	}
	form := url.Values{
		"grant_type":    {"authorization_code"},
		"code":          {r.URL.Query().Get("code")},
		"redirect_uri":  {s.redirectURI()},
		"client_id":     {s.cfg.OIDC.ClientID},
		"client_secret": {s.cfg.OIDC.ClientSecret},
		"code_verifier": {verifier},
	}
	req, _ := http.NewRequestWithContext(ctx, http.MethodPost, p.Token, strings.NewReader(form.Encode()))
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	req.Header.Set("Accept", "application/json")
	res, err := oidcClient.Do(req)
	if err != nil {
		fail("sso_unavailable")
		return
	}
	defer res.Body.Close()
	var tok struct {
		IDToken string `json:"id_token"`
	}
	if res.StatusCode != http.StatusOK || json.NewDecoder(io.LimitReader(res.Body, 1<<20)).Decode(&tok) != nil || tok.IDToken == "" {
		fail("sso_denied")
		return
	}
	claims, err := decodeIDToken(tok.IDToken)
	if err != nil || strings.TrimRight(claims.Issuer, "/") != s.cfg.OIDC.Issuer || !claims.hasAudience(s.cfg.OIDC.ClientID) ||
		claims.Nonce != nonce || claims.Subject == "" || time.Unix(claims.Expiry, 0).Before(s.now()) {
		fail("sso_invalid")
		return
	}
	id, err := s.oidcUser(ctx, claims)
	if err != nil {
		fail("sso_no_account")
		return
	}
	if _, err := s.startSession(ctx, w, id); err != nil {
		fail("sso_unavailable")
		return
	}
	http.Redirect(w, r, safeReturn(returnTo), http.StatusFound)
}

// oidcUser finds the person by subject, then by email (linking it), or
// creates them.
func (s *Service) oidcUser(ctx context.Context, c idClaims) (int64, error) {
	subject := s.cfg.OIDC.Issuer + "|" + c.Subject
	email := strings.ToLower(strings.TrimSpace(c.Email))
	// An unproven address opens nobody's account and makes no administrator.
	proven := email
	if c.emailRefused() {
		proven = ""
	}
	admin := false
	for _, e := range s.cfg.OIDC.AdminEmails {
		if proven != "" && e == proven {
			admin = true
		}
	}
	var id int64
	var active bool
	err := s.db.QueryRowContext(ctx, "SELECT id, active FROM insight.users WHERE oidc_subject = $1", subject).Scan(&id, &active)
	if errors.Is(err, sql.ErrNoRows) && proven != "" {
		err = s.db.QueryRowContext(ctx, `UPDATE insight.users SET oidc_subject = $1 WHERE lower(email) = $2 AND oidc_subject IS NULL
			RETURNING id, active`, subject, proven).Scan(&id, &active)
	}
	if errors.Is(err, sql.ErrNoRows) {
		if !s.cfg.OIDC.AutoCreate {
			return 0, errors.New("no account")
		}
		role := s.cfg.OIDC.DefaultRole
		if admin {
			role = RoleAdmin
		}
		username := strings.ToLower(firstNonEmpty(c.Username, email, c.Subject))
		name := firstNonEmpty(c.Name, c.Username, email)
		err = s.db.QueryRowContext(ctx, `INSERT INTO insight.users (username, full_name, email, role, oidc_subject, siem)
			VALUES ($1, $2, $3, $4, $5, $6)
			ON CONFLICT (username) DO NOTHING RETURNING id, active`,
			username, name, email, role, subject, role == RoleAdmin).Scan(&id, &active)
		if errors.Is(err, sql.ErrNoRows) {
			// The username is taken by someone else: keep it unique.
			err = s.db.QueryRowContext(ctx, `INSERT INTO insight.users (username, full_name, email, role, oidc_subject, siem)
				VALUES ($1, $2, $3, $4, $5, $6) RETURNING id, active`,
				username+"-"+randomString(3), name, email, role, subject, role == RoleAdmin).Scan(&id, &active)
		}
	}
	if err != nil {
		return 0, err
	}
	if !active {
		return 0, errors.New("disabled")
	}
	if admin {
		_, _ = s.db.ExecContext(ctx, "UPDATE insight.users SET role = 'admin', siem = TRUE WHERE id = $1", id)
	}
	return id, nil
}

func firstNonEmpty(v ...string) string {
	for _, s := range v {
		if strings.TrimSpace(s) != "" {
			return strings.TrimSpace(s)
		}
	}
	return ""
}
