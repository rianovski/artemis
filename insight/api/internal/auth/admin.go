package auth

import (
	"context"
	"crypto/sha256"
	"database/sql"
	"errors"
	"log/slog"
	"net/http"
	"strconv"
	"strings"

	"golang.org/x/crypto/bcrypt"
)

func pathID(r *http.Request, name string) (int64, bool) {
	id, err := strconv.ParseInt(r.PathValue(name), 10, 64)
	return id, err == nil && id > 0
}

func serverError(w http.ResponseWriter, err error) {
	slog.Error("auth: request failed", slog.String("cause", err.Error()))
	writeError(w, http.StatusInternalServerError, "something went wrong")
}

func isUnique(err error) bool { return err != nil && strings.Contains(err.Error(), "23505") }

// ---- users ----

func (s *Service) listUsers(w http.ResponseWriter, r *http.Request, _ *User) {
	rows, err := s.db.QueryContext(r.Context(), "SELECT "+userColumns+" FROM insight.users u ORDER BY lower(u.username)")
	if err != nil {
		serverError(w, err)
		return
	}
	defer rows.Close()
	out := []*User{}
	for rows.Next() {
		u, err := scanUser(rows)
		if err != nil {
			serverError(w, err)
			return
		}
		out = append(out, u)
	}
	writeJSON(w, http.StatusOK, out)
}

type userInput struct {
	Username *string   `json:"username"`
	FullName *string   `json:"full_name"`
	Email    *string   `json:"email"`
	Role     *string   `json:"role"`
	Password *string   `json:"password"`
	Active   *bool     `json:"active"`
	SIEM     *bool     `json:"siem"`
	Teams    *[]string `json:"teams"`
}

func (s *Service) createUser(w http.ResponseWriter, r *http.Request, _ *User) {
	var in userInput
	if err := readJSON(r, &in); err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	username := ""
	if in.Username != nil {
		username = strings.ToLower(strings.TrimSpace(*in.Username))
	}
	if username == "" || strings.ContainsAny(username, " \t/") {
		writeError(w, http.StatusBadRequest, "username is required and has no spaces")
		return
	}
	role := RoleViewer
	if in.Role != nil {
		role = *in.Role
	}
	if !validRole(role) {
		writeError(w, http.StatusBadRequest, "role is admin, operator or viewer")
		return
	}
	var hash sql.NullString
	if in.Password != nil && *in.Password != "" {
		if err := checkPassword(*in.Password); err != nil {
			writeError(w, http.StatusBadRequest, err.Error())
			return
		}
		h, err := bcrypt.GenerateFromPassword([]byte(*in.Password), bcrypt.DefaultCost)
		if err != nil {
			serverError(w, err)
			return
		}
		hash = sql.NullString{String: string(h), Valid: true}
	}
	var id int64
	err := s.db.QueryRowContext(r.Context(), `INSERT INTO insight.users (username, full_name, email, role, password_hash, siem)
		VALUES ($1, $2, $3, $4, $5, $6) RETURNING id`,
		username, deref(in.FullName), strings.ToLower(deref(in.Email)), role, hash, role == RoleAdmin || (in.SIEM != nil && *in.SIEM)).Scan(&id)
	if isUnique(err) {
		writeError(w, http.StatusConflict, "that username is taken")
		return
	}
	if err != nil {
		serverError(w, err)
		return
	}
	if in.Teams != nil {
		if err := s.setUserTeams(r.Context(), id, *in.Teams); err != nil {
			serverError(w, err)
			return
		}
	}
	u, _ := s.loadUser(r.Context(), "WHERE u.id = $1", id)
	writeJSON(w, http.StatusCreated, u)
}

func deref(p *string) string {
	if p == nil {
		return ""
	}
	return strings.TrimSpace(*p)
}

func (s *Service) updateUser(w http.ResponseWriter, r *http.Request, me *User) {
	id, ok := pathID(r, "id")
	if !ok {
		writeError(w, http.StatusBadRequest, "bad user id")
		return
	}
	var in userInput
	if err := readJSON(r, &in); err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	if id == me.ID && ((in.Role != nil && *in.Role != RoleAdmin) || (in.Active != nil && !*in.Active)) {
		writeError(w, http.StatusBadRequest, "you cannot remove your own administrator access")
		return
	}
	ctx := r.Context()
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		serverError(w, err)
		return
	}
	defer tx.Rollback()
	set := func(col string, v any) error {
		res, err := tx.ExecContext(ctx, "UPDATE insight.users SET "+col+" = $1 WHERE id = $2", v, id)
		if err == nil {
			if n, _ := res.RowsAffected(); n == 0 {
				return sql.ErrNoRows
			}
		}
		return err
	}
	var steps []error
	if in.FullName != nil {
		steps = append(steps, set("full_name", deref(in.FullName)))
	}
	if in.Email != nil {
		steps = append(steps, set("email", strings.ToLower(deref(in.Email))))
	}
	if in.Role != nil {
		if !validRole(*in.Role) {
			writeError(w, http.StatusBadRequest, "role is admin, operator or viewer")
			return
		}
		steps = append(steps, set("role", *in.Role))
	}
	if in.Active != nil {
		steps = append(steps, set("active", *in.Active))
		if !*in.Active {
			_, _ = tx.ExecContext(ctx, "DELETE FROM insight.sessions WHERE user_id = $1", id)
			_, _ = tx.ExecContext(ctx, "DELETE FROM insight.api_tokens WHERE user_id = $1", id)
		}
	}
	if in.SIEM != nil {
		steps = append(steps, set("siem", *in.SIEM))
	}
	if in.Password != nil {
		if err := checkPassword(*in.Password); err != nil {
			writeError(w, http.StatusBadRequest, err.Error())
			return
		}
		h, err := bcrypt.GenerateFromPassword([]byte(*in.Password), bcrypt.DefaultCost)
		if err != nil {
			serverError(w, err)
			return
		}
		steps = append(steps, set("password_hash", string(h)))
		_, _ = tx.ExecContext(ctx, "DELETE FROM insight.sessions WHERE user_id = $1", id)
		_, _ = tx.ExecContext(ctx, "DELETE FROM insight.api_tokens WHERE user_id = $1", id)
	}
	for _, err := range steps {
		if errors.Is(err, sql.ErrNoRows) {
			writeError(w, http.StatusNotFound, "user not found")
			return
		}
		if err != nil {
			serverError(w, err)
			return
		}
	}
	if in.Teams != nil {
		if err := setTeams(ctx, tx, id, *in.Teams); err != nil {
			serverError(w, err)
			return
		}
	}
	if err := tx.Commit(); err != nil {
		serverError(w, err)
		return
	}
	u, err := s.loadUser(ctx, "WHERE u.id = $1", id)
	if errors.Is(err, sql.ErrNoRows) {
		writeError(w, http.StatusNotFound, "user not found")
		return
	}
	writeJSON(w, http.StatusOK, u)
}

func (s *Service) setUserTeams(ctx context.Context, id int64, teams []string) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if err := setTeams(ctx, tx, id, teams); err != nil {
		return err
	}
	return tx.Commit()
}

func setTeams(ctx context.Context, tx *sql.Tx, userID int64, teams []string) error {
	if _, err := tx.ExecContext(ctx, "DELETE FROM insight.team_members WHERE user_id = $1", userID); err != nil {
		return err
	}
	for _, t := range teams {
		tid, err := strconv.ParseInt(strings.TrimSpace(t), 10, 64)
		if err != nil {
			continue
		}
		if _, err := tx.ExecContext(ctx, `INSERT INTO insight.team_members (team_id, user_id)
			SELECT id, $2 FROM insight.teams WHERE id = $1 ON CONFLICT DO NOTHING`, tid, userID); err != nil {
			return err
		}
	}
	return nil
}

func (s *Service) deleteUser(w http.ResponseWriter, r *http.Request, me *User) {
	id, ok := pathID(r, "id")
	if !ok {
		writeError(w, http.StatusBadRequest, "bad user id")
		return
	}
	if id == me.ID {
		writeError(w, http.StatusBadRequest, "you cannot delete yourself")
		return
	}
	res, err := s.db.ExecContext(r.Context(), "DELETE FROM insight.users WHERE id = $1", id)
	if err != nil {
		serverError(w, err)
		return
	}
	if n, _ := res.RowsAffected(); n == 0 {
		writeError(w, http.StatusNotFound, "user not found")
		return
	}
	_, _ = s.db.ExecContext(r.Context(), "DELETE FROM insight.project_access WHERE principal_type = 'user' AND principal_id = $1", id)
	writeJSON(w, http.StatusOK, map[string]bool{"ok": true})
}

func (s *Service) changePassword(w http.ResponseWriter, r *http.Request, u *User) {
	var in struct {
		Current string `json:"current"`
		New     string `json:"new"`
	}
	if err := readJSON(r, &in); err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	// Whoever holds a session must not be able to guess the password with it.
	key := "password|" + strconv.FormatInt(u.ID, 10)
	if !s.limiter.begin(key, s.now()) {
		writeError(w, http.StatusTooManyRequests, "too many attempts; try again in 15 minutes")
		return
	}
	_, err := s.passwordLogin(r.Context(), u.Username, in.Current)
	if errors.Is(err, errBadLogin) {
		writeError(w, http.StatusBadRequest, "current password is wrong")
		return
	}
	if err != nil {
		s.limiter.undo(key)
		serverError(w, err)
		return
	}
	s.limiter.reset(key)
	if err := checkPassword(in.New); err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	h, err := bcrypt.GenerateFromPassword([]byte(in.New), bcrypt.DefaultCost)
	if err != nil {
		serverError(w, err)
		return
	}
	// Whoever knew the old password may have made a token with it. Tokens go
	// first: failing here leaves the old password, not a forgotten token.
	if _, err := s.db.ExecContext(r.Context(), "DELETE FROM insight.api_tokens WHERE user_id = $1", u.ID); err != nil {
		serverError(w, err)
		return
	}
	// A changed password ends the person's other sessions: one of them may be
	// why it was changed.
	current := sha256.Sum256([]byte(tokenOf(r)))
	if _, err := s.db.ExecContext(r.Context(), `WITH ended AS (DELETE FROM insight.sessions WHERE user_id = $2 AND token_hash <> $3)
		UPDATE insight.users SET password_hash = $1 WHERE id = $2`, string(h), u.ID, current[:]); err != nil {
		serverError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]bool{"ok": true})
}

// ---- teams ----

type team struct {
	ID      int64   `json:"id"`
	Name    string  `json:"name"`
	Members []int64 `json:"members"`
}

func (s *Service) listTeams(w http.ResponseWriter, r *http.Request, _ *User) {
	rows, err := s.db.QueryContext(r.Context(), `SELECT t.id, t.name,
		COALESCE((SELECT array_to_string(array_agg(m.user_id ORDER BY m.user_id), ',') FROM insight.team_members m WHERE m.team_id = t.id), '')
		FROM insight.teams t ORDER BY lower(t.name)`)
	if err != nil {
		serverError(w, err)
		return
	}
	defer rows.Close()
	out := []team{}
	for rows.Next() {
		var t team
		var members string
		if err := rows.Scan(&t.ID, &t.Name, &members); err != nil {
			serverError(w, err)
			return
		}
		t.Members = []int64{}
		for _, m := range strings.Split(members, ",") {
			if id, err := strconv.ParseInt(m, 10, 64); err == nil {
				t.Members = append(t.Members, id)
			}
		}
		out = append(out, t)
	}
	writeJSON(w, http.StatusOK, out)
}

type teamInput struct {
	Name    *string  `json:"name"`
	Members *[]int64 `json:"members"`
}

func (s *Service) createTeam(w http.ResponseWriter, r *http.Request, _ *User) {
	var in teamInput
	if err := readJSON(r, &in); err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	name := deref(in.Name)
	if name == "" {
		writeError(w, http.StatusBadRequest, "team name is required")
		return
	}
	var id int64
	err := s.db.QueryRowContext(r.Context(), "INSERT INTO insight.teams (name) VALUES ($1) RETURNING id", name).Scan(&id)
	if isUnique(err) {
		writeError(w, http.StatusConflict, "a team with that name exists")
		return
	}
	if err != nil {
		serverError(w, err)
		return
	}
	if in.Members != nil {
		if err := s.setMembers(r.Context(), id, *in.Members); err != nil {
			serverError(w, err)
			return
		}
	}
	writeJSON(w, http.StatusCreated, map[string]any{"id": id, "name": name})
}

func (s *Service) setMembers(ctx context.Context, teamID int64, members []int64) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if _, err := tx.ExecContext(ctx, "DELETE FROM insight.team_members WHERE team_id = $1", teamID); err != nil {
		return err
	}
	for _, uid := range members {
		if _, err := tx.ExecContext(ctx, `INSERT INTO insight.team_members (team_id, user_id)
			SELECT $1, id FROM insight.users WHERE id = $2 ON CONFLICT DO NOTHING`, teamID, uid); err != nil {
			return err
		}
	}
	return tx.Commit()
}

func (s *Service) updateTeam(w http.ResponseWriter, r *http.Request, _ *User) {
	id, ok := pathID(r, "id")
	if !ok {
		writeError(w, http.StatusBadRequest, "bad team id")
		return
	}
	var in teamInput
	if err := readJSON(r, &in); err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	if in.Name != nil {
		if deref(in.Name) == "" {
			writeError(w, http.StatusBadRequest, "team name is required")
			return
		}
		res, err := s.db.ExecContext(r.Context(), "UPDATE insight.teams SET name = $1 WHERE id = $2", deref(in.Name), id)
		if isUnique(err) {
			writeError(w, http.StatusConflict, "a team with that name exists")
			return
		}
		if err != nil {
			serverError(w, err)
			return
		}
		if n, _ := res.RowsAffected(); n == 0 {
			writeError(w, http.StatusNotFound, "team not found")
			return
		}
	}
	if in.Members != nil {
		if err := s.setMembers(r.Context(), id, *in.Members); err != nil {
			serverError(w, err)
			return
		}
	}
	writeJSON(w, http.StatusOK, map[string]bool{"ok": true})
}

func (s *Service) deleteTeam(w http.ResponseWriter, r *http.Request, _ *User) {
	id, ok := pathID(r, "id")
	if !ok {
		writeError(w, http.StatusBadRequest, "bad team id")
		return
	}
	res, err := s.db.ExecContext(r.Context(), "DELETE FROM insight.teams WHERE id = $1", id)
	if err != nil {
		serverError(w, err)
		return
	}
	if n, _ := res.RowsAffected(); n == 0 {
		writeError(w, http.StatusNotFound, "team not found")
		return
	}
	_, _ = s.db.ExecContext(r.Context(), "DELETE FROM insight.project_access WHERE principal_type = 'team' AND principal_id = $1", id)
	writeJSON(w, http.StatusOK, map[string]bool{"ok": true})
}

// ---- per-project access (every grant is View; admins see everything) ----

func (s *Service) accessSummary(w http.ResponseWriter, r *http.Request, _ *User) {
	rows, err := s.db.QueryContext(r.Context(), `SELECT project_id,
		count(*) FILTER (WHERE principal_type = 'user'), count(*) FILTER (WHERE principal_type = 'team')
		FROM insight.project_access GROUP BY project_id`)
	if err != nil {
		serverError(w, err)
		return
	}
	defer rows.Close()
	out := map[string]map[string]int{}
	for rows.Next() {
		var pid int64
		var users, teams int
		if err := rows.Scan(&pid, &users, &teams); err != nil {
			serverError(w, err)
			return
		}
		out[strconv.FormatInt(pid, 10)] = map[string]int{"users": users, "teams": teams}
	}
	writeJSON(w, http.StatusOK, out)
}

func (s *Service) projectExists(w http.ResponseWriter, r *http.Request, id int64) bool {
	var one int
	err := s.db.QueryRowContext(r.Context(), "SELECT 1 FROM observability.observability_projects WHERE id = $1", id).Scan(&one)
	if errors.Is(err, sql.ErrNoRows) {
		writeError(w, http.StatusNotFound, "project not found")
		return false
	}
	if err != nil {
		serverError(w, err)
		return false
	}
	return true
}

func (s *Service) accessOf(w http.ResponseWriter, r *http.Request, _ *User) {
	id, ok := pathID(r, "project")
	if !ok {
		writeError(w, http.StatusBadRequest, "bad project id")
		return
	}
	if !s.projectExists(w, r, id) {
		return
	}
	type principal struct {
		Type      string `json:"principal_type"`
		ID        int64  `json:"id"`
		Name      string `json:"name"`
		GrantedBy string `json:"granted_by"`
		GrantedAt string `json:"granted_at"`
	}
	rows, err := s.db.QueryContext(r.Context(), `SELECT a.principal_type, a.principal_id,
		CASE WHEN a.principal_type = 'user' THEN COALESCE(NULLIF(u.full_name, ''), u.username) ELSE t.name END,
		COALESCE(NULLIF(g.full_name, ''), g.username, ''), to_char(a.granted_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')
		FROM insight.project_access a
		LEFT JOIN insight.users u ON a.principal_type = 'user' AND u.id = a.principal_id
		LEFT JOIN insight.teams t ON a.principal_type = 'team' AND t.id = a.principal_id
		LEFT JOIN insight.users g ON g.id = a.granted_by
		WHERE a.project_id = $1 ORDER BY 1, 3`, id)
	if err != nil {
		serverError(w, err)
		return
	}
	defer rows.Close()
	out := map[string][]principal{"users": {}, "teams": {}}
	for rows.Next() {
		var p principal
		var name sql.NullString
		if err := rows.Scan(&p.Type, &p.ID, &name, &p.GrantedBy, &p.GrantedAt); err != nil {
			serverError(w, err)
			return
		}
		p.Name = name.String
		out[p.Type+"s"] = append(out[p.Type+"s"], p)
	}
	writeJSON(w, http.StatusOK, out)
}

func (s *Service) grantAccess(w http.ResponseWriter, r *http.Request, me *User) {
	id, ok := pathID(r, "project")
	if !ok {
		writeError(w, http.StatusBadRequest, "bad project id")
		return
	}
	var in struct {
		Type string `json:"principal_type"`
		ID   int64  `json:"principal_id"`
	}
	if err := readJSON(r, &in); err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	table := map[string]string{"user": "insight.users", "team": "insight.teams"}[in.Type]
	if table == "" {
		writeError(w, http.StatusBadRequest, "principal_type is user or team")
		return
	}
	if !s.projectExists(w, r, id) {
		return
	}
	var one int
	if err := s.db.QueryRowContext(r.Context(), "SELECT 1 FROM "+table+" WHERE id = $1", in.ID).Scan(&one); err != nil {
		writeError(w, http.StatusNotFound, in.Type+" not found")
		return
	}
	if _, err := s.db.ExecContext(r.Context(), `INSERT INTO insight.project_access (project_id, principal_type, principal_id, granted_by)
		VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING`, id, in.Type, in.ID, me.ID); err != nil {
		serverError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]bool{"ok": true})
}

func (s *Service) revokeAccess(w http.ResponseWriter, r *http.Request, _ *User) {
	id, ok1 := pathID(r, "project")
	pid, ok2 := pathID(r, "principal")
	typ := r.PathValue("type")
	if !ok1 || !ok2 || (typ != "user" && typ != "team") {
		writeError(w, http.StatusBadRequest, "bad grant")
		return
	}
	if _, err := s.db.ExecContext(r.Context(), "DELETE FROM insight.project_access WHERE project_id = $1 AND principal_type = $2 AND principal_id = $3",
		id, typ, pid); err != nil {
		serverError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]bool{"ok": true})
}
