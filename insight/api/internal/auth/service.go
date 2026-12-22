package auth

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"database/sql"
	"encoding/base64"
	"errors"
	"log/slog"
	"net/http"
	"strconv"
	"strings"
	"sync"
	"time"

	"golang.org/x/crypto/bcrypt"
)

// CookieName carries the session token in the browser.
const CookieName = "artemis_session"

// Config is read from the environment by FromEnv.
type Config struct {
	PublicURL      string        // https://insight.example.com, for OIDC redirects and cookie Secure
	SessionTTL     time.Duration // default 12h
	PasswordLogin  bool          // default true
	AdminUsername  string        // first administrator, created when there are no users
	AdminPassword  string
	MCP            bool // AI assistants may read with personal tokens; default true
	OIDC           OIDCConfig
	CookieInsecure bool // plain-HTTP local runs only
}

// FromEnv reads ARTEMIS_* settings.
func FromEnv(env func(string) string) Config {
	c := Config{
		PublicURL:     strings.TrimRight(strings.TrimSpace(env("ARTEMIS_PUBLIC_URL")), "/"),
		SessionTTL:    12 * time.Hour,
		PasswordLogin: strings.TrimSpace(env("ARTEMIS_PASSWORD_LOGIN")) != "false",
		MCP:           strings.TrimSpace(env("ARTEMIS_MCP")) != "false",
		AdminUsername: strings.TrimSpace(env("ARTEMIS_ADMIN_USERNAME")),
		AdminPassword: env("ARTEMIS_ADMIN_PASSWORD"),
		OIDC:          oidcFromEnv(env),
	}
	if h, err := strconv.Atoi(strings.TrimSpace(env("ARTEMIS_SESSION_HOURS"))); err == nil && h > 0 {
		c.SessionTTL = time.Duration(h) * time.Hour
	}
	c.CookieInsecure = strings.HasPrefix(c.PublicURL, "http://") || env("ARTEMIS_COOKIE_INSECURE") == "true"
	return c
}

// User is a signed-in person.
type User struct {
	ID       int64    `json:"id"`
	Username string   `json:"username"`
	FullName string   `json:"full_name"`
	Email    string   `json:"email"`
	Role     string   `json:"role"`
	Active   bool     `json:"active"`
	SIEM     bool     `json:"siem"`
	SSO      bool     `json:"sso"`
	Teams    []string `json:"teams"`
	HasPass  bool     `json:"has_password"`
}

// Service holds the database and settings.
type Service struct {
	db       *sql.DB
	cfg      Config
	now      func() time.Time
	limiter  *limiter
	oidcMeta *oidcProvider
}

// New makes the service; call Migrate and Bootstrap before serving.
func New(db *sql.DB, cfg Config) *Service {
	return &Service{db: db, cfg: cfg, now: time.Now, limiter: newLimiter(5, 15*time.Minute)}
}

// Bootstrap creates the first administrator from ARTEMIS_ADMIN_USERNAME and
// ARTEMIS_ADMIN_PASSWORD when the users table is empty.
func (s *Service) Bootstrap(ctx context.Context) error {
	var n int
	if err := s.db.QueryRowContext(ctx, "SELECT count(*) FROM insight.users").Scan(&n); err != nil {
		return err
	}
	if n > 0 {
		return nil
	}
	if s.cfg.AdminUsername == "" || s.cfg.AdminPassword == "" {
		slog.Warn("auth: no users yet; set ARTEMIS_ADMIN_USERNAME and ARTEMIS_ADMIN_PASSWORD to create the first administrator")
		return nil
	}
	if err := checkPassword(s.cfg.AdminPassword); err != nil {
		return err
	}
	hash, err := bcrypt.GenerateFromPassword([]byte(s.cfg.AdminPassword), bcrypt.DefaultCost)
	if err != nil {
		return err
	}
	_, err = s.db.ExecContext(ctx, `INSERT INTO insight.users (username, full_name, password_hash, role, siem)
		VALUES ($1, 'Administrator', $2, 'admin', TRUE)`, strings.ToLower(s.cfg.AdminUsername), string(hash))
	if err == nil {
		slog.Info("auth: first administrator created", slog.String("username", s.cfg.AdminUsername))
	}
	return err
}

func checkPassword(p string) error {
	if len(p) < 10 {
		return errors.New("password must be at least 10 characters")
	}
	if len(p) > 72 {
		return errors.New("password must be at most 72 bytes")
	}
	return nil
}

var errBadLogin = errors.New("wrong username or password")

var dummyHash, _ = bcrypt.GenerateFromPassword([]byte("artemis-insight-dummy"), bcrypt.DefaultCost)

// passwordLogin checks a username and password.
func (s *Service) passwordLogin(ctx context.Context, username, password string) (int64, error) {
	var id int64
	var hash sql.NullString
	var active bool
	err := s.db.QueryRowContext(ctx, "SELECT id, password_hash, active FROM insight.users WHERE username = $1",
		strings.ToLower(strings.TrimSpace(username))).Scan(&id, &hash, &active)
	if errors.Is(err, sql.ErrNoRows) || (err == nil && !hash.Valid) {
		// Same cost as a real check, so timing does not tell which users exist.
		_ = bcrypt.CompareHashAndPassword(dummyHash, []byte(password))
		return 0, errBadLogin
	}
	if err != nil {
		return 0, err
	}
	if bcrypt.CompareHashAndPassword([]byte(hash.String), []byte(password)) != nil || !active {
		return 0, errBadLogin
	}
	return id, nil
}

// startSession stores a new session and sets its cookie.
func (s *Service) startSession(ctx context.Context, w http.ResponseWriter, userID int64) (string, error) {
	raw := make([]byte, 32)
	if _, err := rand.Read(raw); err != nil {
		return "", err
	}
	token := base64.RawURLEncoding.EncodeToString(raw)
	sum := sha256.Sum256([]byte(token))
	expires := s.now().Add(s.cfg.SessionTTL)
	if _, err := s.db.ExecContext(ctx, "INSERT INTO insight.sessions (token_hash, user_id, expires_at) VALUES ($1, $2, $3)",
		sum[:], userID, expires); err != nil {
		return "", err
	}
	_, _ = s.db.ExecContext(ctx, "UPDATE insight.users SET last_login_at = now() WHERE id = $1", userID)
	_, _ = s.db.ExecContext(ctx, "DELETE FROM insight.sessions WHERE expires_at < now()")
	http.SetCookie(w, &http.Cookie{Name: CookieName, Value: token, Path: "/", Expires: expires, HttpOnly: true,
		Secure: !s.cfg.CookieInsecure, SameSite: http.SameSiteLaxMode})
	return token, nil
}

func tokenOf(r *http.Request) string {
	if h := r.Header.Get("Authorization"); strings.HasPrefix(h, "Bearer ") {
		return strings.TrimSpace(h[7:])
	}
	if c, err := r.Cookie(CookieName); err == nil {
		return c.Value
	}
	return ""
}

// UserOf returns the request's signed-in user, or nil.
func (s *Service) UserOf(r *http.Request) *User {
	if u, ok := r.Context().Value(userKey{}).(*User); ok {
		return u
	}
	token := tokenOf(r)
	if token == "" {
		return nil
	}
	sum := sha256.Sum256([]byte(token))
	u, err := s.loadUser(r.Context(), `JOIN insight.sessions s ON s.user_id = u.id
		WHERE s.token_hash = $1 AND s.expires_at > now() AND u.active`, sum[:])
	if err != nil {
		return nil
	}
	return u
}

const userColumns = `u.id, u.username, u.full_name, u.email, u.role, u.active, u.siem, u.oidc_subject IS NOT NULL,
	u.password_hash IS NOT NULL,
	COALESCE((SELECT array_to_string(array_agg(m.team_id::text ORDER BY m.team_id), ',') FROM insight.team_members m WHERE m.user_id = u.id), '')`

func scanUser(row interface{ Scan(...any) error }) (*User, error) {
	var u User
	var teams string
	if err := row.Scan(&u.ID, &u.Username, &u.FullName, &u.Email, &u.Role, &u.Active, &u.SIEM, &u.SSO, &u.HasPass, &teams); err != nil {
		return nil, err
	}
	u.Teams = []string{}
	if teams != "" {
		u.Teams = strings.Split(teams, ",")
	}
	return &u, nil
}

func (s *Service) loadUser(ctx context.Context, where string, args ...any) (*User, error) {
	return scanUser(s.db.QueryRowContext(ctx, "SELECT "+userColumns+" FROM insight.users u "+where, args...))
}

func (s *Service) endSession(ctx context.Context, r *http.Request, w http.ResponseWriter) {
	if token := tokenOf(r); token != "" {
		sum := sha256.Sum256([]byte(token))
		_, _ = s.db.ExecContext(ctx, "DELETE FROM insight.sessions WHERE token_hash = $1", sum[:])
	}
	http.SetCookie(w, &http.Cookie{Name: CookieName, Value: "", Path: "/", MaxAge: -1, HttpOnly: true,
		Secure: !s.cfg.CookieInsecure, SameSite: http.SameSiteLaxMode})
}

// limiter counts failed sign-ins per key in a window.
type limiter struct {
	mu     sync.Mutex
	max    int
	window time.Duration
	fails  map[string][]time.Time
}

func newLimiter(max int, window time.Duration) *limiter {
	return &limiter{max: max, window: window, fails: map[string][]time.Time{}}
}

func (l *limiter) blocked(key string, now time.Time) bool {
	l.mu.Lock()
	defer l.mu.Unlock()
	kept := l.fails[key][:0]
	for _, t := range l.fails[key] {
		if now.Sub(t) < l.window {
			kept = append(kept, t)
		}
	}
	l.fails[key] = kept
	return len(kept) >= l.max
}

func (l *limiter) fail(key string, now time.Time) {
	l.mu.Lock()
	defer l.mu.Unlock()
	l.fails[key] = append(l.fails[key], now)
}

func (l *limiter) reset(key string) {
	l.mu.Lock()
	defer l.mu.Unlock()
	delete(l.fails, key)
}
