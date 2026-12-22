package auth

import (
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"
	"strings"

	"artemis-insight/internal/observability/httpapi"
)

// HeaderCSRF must be on every state-changing request signed in by cookie: a
// cross-site form cannot set it, and a script on another site would need a
// CORS preflight this server never grants.
const HeaderCSRF = "X-Artemis-Request"

func writeJSON(w http.ResponseWriter, status int, v any) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(v)
}

func writeError(w http.ResponseWriter, status int, msg string) {
	writeJSON(w, status, map[string]string{"error": msg})
}

func readJSON(r *http.Request, v any) error {
	dec := json.NewDecoder(io.LimitReader(r.Body, 1<<20))
	dec.DisallowUnknownFields()
	if err := dec.Decode(v); err != nil {
		return errors.New("invalid JSON body")
	}
	return nil
}

// CSRF rejects unsafe cookie-authenticated requests without HeaderCSRF.
func CSRF(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.Method {
		case http.MethodGet, http.MethodHead, http.MethodOptions:
		default:
			_, cookieErr := r.Cookie(CookieName)
			bearer := strings.HasPrefix(r.Header.Get("Authorization"), "Bearer ")
			if cookieErr == nil && !bearer && r.Header.Get(HeaderCSRF) == "" {
				writeError(w, http.StatusForbidden, "missing "+HeaderCSRF+" header")
				return
			}
		}
		next.ServeHTTP(w, r)
	})
}

// Register mounts the sign-in, user, team and project-access routes.
func (s *Service) Register(mux *http.ServeMux) {
	mux.HandleFunc("GET /api/auth/config", s.config)
	mux.HandleFunc("POST /api/auth/login", s.login)
	mux.HandleFunc("POST /api/auth/logout", s.logout)
	mux.HandleFunc("GET /api/auth/me", s.me)
	mux.HandleFunc("POST /api/auth/password", s.signedIn(s.changePassword))
	mux.HandleFunc("GET /api/auth/tokens", s.signedIn(s.listTokens))
	mux.HandleFunc("POST /api/auth/tokens", s.signedIn(s.createToken))
	mux.HandleFunc("DELETE /api/auth/tokens/{id}", s.signedIn(s.revokeToken))
	mux.HandleFunc("GET /api/auth/oidc/start", s.oidcStart)
	mux.HandleFunc("GET /api/auth/oidc/callback", s.oidcCallback)

	mux.HandleFunc("GET /api/teams", s.signedIn(s.listTeams))

	mux.HandleFunc("GET /api/admin/users", s.admin(s.listUsers))
	mux.HandleFunc("POST /api/admin/users", s.admin(s.createUser))
	mux.HandleFunc("PATCH /api/admin/users/{id}", s.admin(s.updateUser))
	mux.HandleFunc("DELETE /api/admin/users/{id}", s.admin(s.deleteUser))
	mux.HandleFunc("POST /api/admin/teams", s.admin(s.createTeam))
	mux.HandleFunc("PATCH /api/admin/teams/{id}", s.admin(s.updateTeam))
	mux.HandleFunc("DELETE /api/admin/teams/{id}", s.admin(s.deleteTeam))

	mux.HandleFunc("GET /api/project-access", s.admin(s.accessSummary))
	mux.HandleFunc("GET /api/project-access/{project}", s.admin(s.accessOf))
	mux.HandleFunc("POST /api/project-access/{project}", s.admin(s.grantAccess))
	mux.HandleFunc("DELETE /api/project-access/{project}/{type}/{principal}", s.admin(s.revokeAccess))
}

// maxUsername is longer than any username or email address.
const maxUsername = 320

type userHandler func(http.ResponseWriter, *http.Request, *User)

func (s *Service) signedIn(h userHandler) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		u := s.UserOf(r)
		if u == nil {
			writeError(w, http.StatusUnauthorized, "sign in first")
			return
		}
		h(w, r, u)
	}
}

func (s *Service) admin(h userHandler) http.HandlerFunc {
	return s.signedIn(func(w http.ResponseWriter, r *http.Request, u *User) {
		if u.Role != RoleAdmin {
			writeError(w, http.StatusForbidden, "administrators only")
			return
		}
		h(w, r, u)
	})
}

func (s *Service) config(w http.ResponseWriter, _ *http.Request) {
	writeJSON(w, http.StatusOK, map[string]any{
		"password_login": s.cfg.PasswordLogin,
		"sso":            map[string]any{"enabled": s.cfg.OIDC.Enabled(), "name": s.cfg.OIDC.Name},
	})
}

func (s *Service) login(w http.ResponseWriter, r *http.Request) {
	if !s.cfg.PasswordLogin {
		writeError(w, http.StatusForbidden, "password sign-in is turned off")
		return
	}
	var in struct {
		Username string `json:"username"`
		Password string `json:"password"`
	}
	if err := readJSON(r, &in); err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	if len(in.Username) > maxUsername {
		writeError(w, http.StatusUnauthorized, errBadLogin.Error())
		return
	}
	address, known := s.clientAddress(r)
	key := address + "|" + strings.ToLower(strings.TrimSpace(in.Username))
	now := s.now()
	allowed := s.limiter.begin(key, now)
	if allowed && known && !s.addresses.begin(address, now) {
		s.limiter.undo(key)
		allowed = false
	}
	if !allowed {
		writeError(w, http.StatusTooManyRequests, "too many attempts; try again in 15 minutes")
		return
	}
	id, err := s.passwordLogin(r.Context(), in.Username, in.Password)
	if errors.Is(err, errBadLogin) {
		slog.Warn("auth: wrong username or password", slog.String("from", address))
		writeError(w, http.StatusUnauthorized, err.Error())
		return
	}
	if known {
		s.addresses.undo(address)
	}
	if err != nil {
		s.limiter.undo(key)
		slog.Error("auth: login", slog.String("cause", err.Error()))
		writeError(w, http.StatusServiceUnavailable, "sign-in is unavailable")
		return
	}
	s.limiter.reset(key)
	if _, err := s.startSession(r.Context(), w, id); err != nil {
		writeError(w, http.StatusServiceUnavailable, "sign-in is unavailable")
		return
	}
	u, err := s.loadUser(r.Context(), "WHERE u.id = $1", id)
	if err != nil {
		writeError(w, http.StatusServiceUnavailable, "sign-in is unavailable")
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"user": u})
}

func (s *Service) logout(w http.ResponseWriter, r *http.Request) {
	s.endSession(r.Context(), r, w)
	writeJSON(w, http.StatusOK, map[string]bool{"ok": true})
}

func (s *Service) me(w http.ResponseWriter, r *http.Request) {
	u := s.UserOf(r)
	if u == nil {
		writeError(w, http.StatusUnauthorized, "sign in first")
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"user": u})
}

// Caller turns a request into the observability module's Caller.
func (s *Service) Caller(r *http.Request) httpapi.Caller {
	u := s.UserOf(r)
	if u == nil {
		return httpapi.Caller{}
	}
	role := "guest"
	switch u.Role {
	case RoleAdmin:
		role = "admin"
	case RoleOperator:
		role = "staff"
	}
	return httpapi.Caller{
		Authenticated: true,
		Role:          role,
		Username:      u.Username,
		Teams:         u.Teams,
		Projects:      s.projectPairs(r, u),
		Observability: true,
		SIEM:          u.Role == RoleAdmin || u.SIEM,
	}
}

// projectPairs are the cluster/project keys opened to the user or their teams.
func (s *Service) projectPairs(r *http.Request, u *User) []string {
	rows, err := s.db.QueryContext(r.Context(), `
		SELECT DISTINCT p.cluster, p.project
		FROM insight.project_access a
		JOIN observability.observability_projects p ON p.id = a.project_id
		WHERE (a.principal_type = 'user' AND a.principal_id = $1)
		   OR (a.principal_type = 'team' AND a.principal_id::text = ANY(string_to_array($2, ',')))`,
		u.ID, strings.Join(u.Teams, ","))
	if err != nil {
		slog.Warn("auth: project access could not be read", slog.String("cause", err.Error()))
		return nil
	}
	defer rows.Close()
	var out []string
	for rows.Next() {
		var c, p string
		if rows.Scan(&c, &p) == nil {
			out = append(out, c+"/"+p)
		}
	}
	return out
}
