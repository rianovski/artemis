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
	"time"
)

// Personal access tokens let an AI assistant read Artemis as the person who
// made the token (internal/mcpserver). They open the MCP endpoint only: the
// web API reads sessions, never these, so a token cannot manage users, make
// more tokens or outlive its owner's account.
const (
	// TokenPrefix marks a token, so a leaked one is easy to recognise.
	TokenPrefix = "artemis_mcp_"

	// ScopeRead reads monitoring data; ScopeWrite also works incidents and
	// triages errors, within the owner's role.
	ScopeRead  = "read"
	ScopeWrite = "write"

	maxTokensPerUser = 20
	maxTokenName     = 80
	maxTokenDays     = 90

	// ssoTokenDays is how long after their last sign-in the tokens of someone
	// who only signs in by single sign-on keep working. Artemis is not told
	// when the identity provider removes a person; that they can no longer
	// sign in is the only sign of it.
	ssoTokenDays = 7
)

// Token is a personal access token as its owner sees it; the secret itself
// is shown once, when it is made.
type Token struct {
	ID         int64      `json:"id"`
	Name       string     `json:"name"`
	Scope      string     `json:"scope"`
	CreatedAt  time.Time  `json:"created_at"`
	ExpiresAt  time.Time  `json:"expires_at"`
	LastUsedAt *time.Time `json:"last_used_at"`
}

// ErrBadToken is an unknown, expired or revoked token, or one whose owner
// may no longer sign in.
var ErrBadToken = errors.New("invalid or expired access token")

type userKey struct{}

// WithUser makes u the signed-in user of requests that carry ctx. Only this
// process can set it, so a request from outside never brings its own user.
func WithUser(ctx context.Context, u *User) context.Context {
	return context.WithValue(ctx, userKey{}, u)
}

// UserOfToken returns the token and its owner, or ErrBadToken.
func (s *Service) UserOfToken(ctx context.Context, secret string) (*User, *Token, error) {
	if !strings.HasPrefix(secret, TokenPrefix) {
		return nil, nil, ErrBadToken
	}
	sum := sha256.Sum256([]byte(secret))
	var t Token
	var owner int64
	err := s.db.QueryRowContext(ctx, `SELECT id, user_id, name, scope, created_at, expires_at FROM insight.api_tokens
		WHERE token_hash = $1 AND expires_at > now()`, sum[:]).Scan(&t.ID, &owner, &t.Name, &t.Scope, &t.CreatedAt, &t.ExpiresAt)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil, ErrBadToken
	}
	if err != nil {
		return nil, nil, err
	}
	u, err := s.loadUser(ctx, `WHERE u.id = $1 AND u.active AND (u.password_hash IS NOT NULL
		OR u.last_login_at > now() - make_interval(days => $2))`, owner, ssoTokenDays)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil, ErrBadToken
	}
	if err != nil {
		return nil, nil, err
	}
	// Once a minute is enough to tell a used token from a forgotten one.
	if _, err := s.db.ExecContext(ctx, `UPDATE insight.api_tokens SET last_used_at = now()
		WHERE id = $1 AND (last_used_at IS NULL OR last_used_at < now() - interval '1 minute')`, t.ID); err != nil {
		slog.Warn("auth: token use could not be recorded", slog.String("cause", err.Error()))
	}
	return u, &t, nil
}

func (s *Service) listTokens(w http.ResponseWriter, r *http.Request, u *User) {
	rows, err := s.db.QueryContext(r.Context(), `SELECT id, name, scope, created_at, expires_at, last_used_at
		FROM insight.api_tokens WHERE user_id = $1 ORDER BY created_at DESC, id DESC`, u.ID)
	if err != nil {
		serverError(w, err)
		return
	}
	defer rows.Close()
	out := []Token{}
	for rows.Next() {
		var t Token
		var used sql.NullTime
		if err := rows.Scan(&t.ID, &t.Name, &t.Scope, &t.CreatedAt, &t.ExpiresAt, &used); err != nil {
			serverError(w, err)
			return
		}
		if used.Valid {
			t.LastUsedAt = &used.Time
		}
		out = append(out, t)
	}
	if err := rows.Err(); err != nil {
		serverError(w, err)
		return
	}
	signInDays := 0
	if !u.HasPass {
		signInDays = ssoTokenDays
	}
	writeJSON(w, http.StatusOK, map[string]any{"enabled": s.cfg.MCP, "tokens": out, "can_write": u.Role != RoleViewer, "sign_in_days": signInDays})
}

func (s *Service) createToken(w http.ResponseWriter, r *http.Request, u *User) {
	var in struct {
		Name  string `json:"name"`
		Scope string `json:"scope"`
		Days  int    `json:"days"`
	}
	if err := readJSON(r, &in); err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	in.Name = strings.TrimSpace(in.Name)
	switch {
	case !s.cfg.MCP:
		writeError(w, http.StatusForbidden, "access for AI assistants is turned off")
		return
	case in.Name == "" || len(in.Name) > maxTokenName:
		writeError(w, http.StatusBadRequest, "name the token, in at most "+strconv.Itoa(maxTokenName)+" characters")
		return
	case in.Scope != ScopeRead && in.Scope != ScopeWrite:
		writeError(w, http.StatusBadRequest, "scope must be read or write")
		return
	case in.Scope == ScopeWrite && u.Role == RoleViewer:
		writeError(w, http.StatusForbidden, "viewers can only make read-only tokens")
		return
	case in.Days < 1 || in.Days > maxTokenDays:
		writeError(w, http.StatusBadRequest, "a token lasts 1 to "+strconv.Itoa(maxTokenDays)+" days")
		return
	}
	raw := make([]byte, 32)
	if _, err := rand.Read(raw); err != nil {
		serverError(w, err)
		return
	}
	secret := TokenPrefix + base64.RawURLEncoding.EncodeToString(raw)
	sum := sha256.Sum256([]byte(secret))
	if _, err := s.db.ExecContext(r.Context(), "DELETE FROM insight.api_tokens WHERE user_id = $1 AND expires_at < now()", u.ID); err != nil {
		serverError(w, err)
		return
	}
	t := Token{Name: in.Name, Scope: in.Scope}
	err := s.db.QueryRowContext(r.Context(), `INSERT INTO insight.api_tokens (user_id, name, token_hash, scope, expires_at)
		SELECT $1, $2, $3, $4, $5 WHERE (SELECT count(*) FROM insight.api_tokens WHERE user_id = $1) < $6
		RETURNING id, created_at, expires_at`,
		u.ID, in.Name, sum[:], in.Scope, s.now().AddDate(0, 0, in.Days), maxTokensPerUser).Scan(&t.ID, &t.CreatedAt, &t.ExpiresAt)
	if errors.Is(err, sql.ErrNoRows) {
		writeError(w, http.StatusConflict, "you have "+strconv.Itoa(maxTokensPerUser)+" tokens; revoke one first")
		return
	}
	if err != nil {
		serverError(w, err)
		return
	}
	slog.Info("auth: access token made", slog.String("by", u.Username), slog.Int64("token", t.ID), slog.String("scope", t.Scope))
	writeJSON(w, http.StatusCreated, map[string]any{"token": t, "secret": secret})
}

func (s *Service) revokeToken(w http.ResponseWriter, r *http.Request, u *User) {
	id, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid id")
		return
	}
	res, err := s.db.ExecContext(r.Context(), "DELETE FROM insight.api_tokens WHERE id = $1 AND user_id = $2", id, u.ID)
	if err != nil {
		serverError(w, err)
		return
	}
	if n, _ := res.RowsAffected(); n == 0 {
		writeError(w, http.StatusNotFound, "token not found")
		return
	}
	slog.Info("auth: access token revoked", slog.String("by", u.Username), slog.Int64("token", id))
	writeJSON(w, http.StatusOK, map[string]bool{"ok": true})
}
