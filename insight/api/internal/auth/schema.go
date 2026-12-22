// Package auth is Artemis Insight's own sign-in: users, teams, sessions,
// password and OIDC sign-in, and the per-project grants the observability
// module reads through its CallerResolver.
package auth

import (
	"context"
	"database/sql"
)

// Roles. The observability module knows them as admin, staff and guest.
const (
	RoleAdmin    = "admin"
	RoleOperator = "operator"
	RoleViewer   = "viewer"
)

func validRole(r string) bool { return r == RoleAdmin || r == RoleOperator || r == RoleViewer }

const schemaSQL = `
CREATE SCHEMA IF NOT EXISTS insight;

CREATE TABLE IF NOT EXISTS insight.users (
	id            BIGSERIAL PRIMARY KEY,
	username      TEXT NOT NULL UNIQUE,
	full_name     TEXT NOT NULL DEFAULT '',
	email         TEXT NOT NULL DEFAULT '',
	password_hash TEXT,
	role          TEXT NOT NULL DEFAULT 'viewer' CHECK (role IN ('admin', 'operator', 'viewer')),
	oidc_subject  TEXT UNIQUE,
	active        BOOLEAN NOT NULL DEFAULT TRUE,
	siem          BOOLEAN NOT NULL DEFAULT FALSE,
	created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
	last_login_at TIMESTAMPTZ
);

CREATE TABLE IF NOT EXISTS insight.teams (
	id         BIGSERIAL PRIMARY KEY,
	name       TEXT NOT NULL UNIQUE,
	created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS insight.team_members (
	team_id BIGINT NOT NULL REFERENCES insight.teams(id) ON DELETE CASCADE,
	user_id BIGINT NOT NULL REFERENCES insight.users(id) ON DELETE CASCADE,
	PRIMARY KEY (team_id, user_id)
);

CREATE TABLE IF NOT EXISTS insight.sessions (
	token_hash BYTEA PRIMARY KEY,
	user_id    BIGINT NOT NULL REFERENCES insight.users(id) ON DELETE CASCADE,
	created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
	expires_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX IF NOT EXISTS sessions_expires ON insight.sessions (expires_at);

CREATE TABLE IF NOT EXISTS insight.api_tokens (
	id           BIGSERIAL PRIMARY KEY,
	user_id      BIGINT NOT NULL REFERENCES insight.users(id) ON DELETE CASCADE,
	name         TEXT NOT NULL,
	token_hash   BYTEA NOT NULL UNIQUE,
	scope        TEXT NOT NULL CHECK (scope IN ('read', 'write')),
	created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
	expires_at   TIMESTAMPTZ NOT NULL,
	last_used_at TIMESTAMPTZ
);
CREATE INDEX IF NOT EXISTS api_tokens_user ON insight.api_tokens (user_id);

CREATE TABLE IF NOT EXISTS insight.oidc_states (
	state      TEXT PRIMARY KEY,
	nonce      TEXT NOT NULL,
	verifier   TEXT NOT NULL,
	return_to  TEXT NOT NULL DEFAULT '/',
	created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS insight.project_access (
	project_id     BIGINT NOT NULL,
	principal_type TEXT NOT NULL CHECK (principal_type IN ('user', 'team')),
	principal_id   BIGINT NOT NULL,
	granted_by     BIGINT,
	granted_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
	PRIMARY KEY (project_id, principal_type, principal_id)
);
`

// Migrate creates the tables; it is safe to run on every start.
func Migrate(ctx context.Context, db *sql.DB) error {
	_, err := db.ExecContext(ctx, schemaSQL)
	return err
}
