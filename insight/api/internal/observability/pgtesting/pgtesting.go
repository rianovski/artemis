// Package pgtesting is a test-only helper (never imported by production
// code) that stands up the subset of the legacy schema (see
// backend/src/app.py's init_db()) needed by this repo's disposable-Postgres
// integration tests. It never touches production data or credentials: every
// caller is gated by the ARTEMIS_TEST_PG_* environment variables and skips
// cleanly when they are unset, matching the pattern already established by
// internal/dbconnect/direct_integration_test.go.
package pgtesting

import (
	"context"
	"database/sql"
	"fmt"
	"os"
	"strconv"
	"testing"

	_ "github.com/jackc/pgx/v5/stdlib"
)

// Config is the set of environment-owned connection parameters used to reach
// a disposable local PostgreSQL container.
type Config struct {
	Host     string
	Port     int
	User     string
	Password string
	DBName   string
}

// EnvOrDefault returns the value of the named environment variable, or
// fallback if it is unset/empty.
func EnvOrDefault(key, fallback string) string {
	if value := os.Getenv(key); value != "" {
		return value
	}
	return fallback
}

// SkipUnlessConfigured skips the calling test unless ARTEMIS_TEST_PG_HOST is
// set, and otherwise returns the full connection Config built from
// ARTEMIS_TEST_PG_* environment variables (with the same defaults used
// elsewhere in this repo's integration tests).
func SkipUnlessConfigured(t *testing.T) Config {
	t.Helper()
	host := os.Getenv("ARTEMIS_TEST_PG_HOST")
	if host == "" {
		t.Skip("ARTEMIS_TEST_PG_HOST not set; skipping disposable-Postgres integration test")
	}
	portText := EnvOrDefault("ARTEMIS_TEST_PG_PORT", "5432")
	port, err := strconv.Atoi(portText)
	if err != nil {
		t.Fatalf("invalid ARTEMIS_TEST_PG_PORT %q: %v", portText, err)
	}
	return Config{
		Host:     host,
		Port:     port,
		User:     EnvOrDefault("ARTEMIS_TEST_PG_USER", "standby"),
		Password: EnvOrDefault("ARTEMIS_TEST_PG_PASSWORD", "standby"),
		DBName:   EnvOrDefault("ARTEMIS_TEST_PG_DBNAME", "standby"),
	}
}

// OpenDB opens a *sql.DB against the disposable Postgres instance described
// by cfg using the pure-Go pgx stdlib driver. Callers must Close the
// returned DB.
func OpenDB(t *testing.T, cfg Config) *sql.DB {
	t.Helper()
	dsn := fmt.Sprintf("postgres://%s:%s@%s:%d/%s?sslmode=disable",
		cfg.User, cfg.Password, cfg.Host, cfg.Port, cfg.DBName)
	db, err := sql.Open("pgx", dsn)
	if err != nil {
		t.Fatalf("sql.Open: %v", err)
	}
	if err := db.Ping(); err != nil {
		db.Close()
		t.Fatalf("db.Ping against disposable Postgres %s:%d: %v", cfg.Host, cfg.Port, err)
	}
	return db
}

// schemaStatements mirrors, in reduced form, the subset of
// backend/src/app.py's init_db() CREATE TABLE / ALTER TABLE statements
// needed by this repo's repository integration tests: operation_team,
// operation_team_area, operation_member, operation_member_standby (roster
// overrides), and the four Smart Contract tables touched by
// internal/smartcontract's ProjectSQLRepository (smart_contract_projects,
// project_repositories, project_infrastructure_specs, audit_events). Column
// names/types/constraints are copied verbatim from init_db(); this file is
// test-only and does not run against, or alter, any production database.
var schemaStatements = []string{
	`CREATE TABLE IF NOT EXISTS operation_team (
		team_id VARCHAR(50) PRIMARY KEY,
		name VARCHAR(100) NOT NULL
	);`,
	`CREATE TABLE IF NOT EXISTS operation_team_area (
		area_id VARCHAR(50) PRIMARY KEY,
		team_id VARCHAR(50) REFERENCES operation_team(team_id) ON DELETE CASCADE,
		name VARCHAR(100) NOT NULL
	);`,
	`CREATE TABLE IF NOT EXISTS operation_member (
		member_id VARCHAR(50) PRIMARY KEY,
		team_id VARCHAR(50) REFERENCES operation_team(team_id) NOT NULL,
		area_id VARCHAR(50) REFERENCES operation_team_area(area_id),
		name VARCHAR(100) NOT NULL,
		initial VARCHAR(10),
		no_hp VARCHAR(50),
		order_index INT NOT NULL,
		npk VARCHAR(50),
		email VARCHAR(100),
		role_level VARCHAR(50) DEFAULT 'guest',
		password VARCHAR(255),
		origin VARCHAR(50) DEFAULT 'Local',
		helios_access BOOLEAN NOT NULL DEFAULT FALSE,
		console_access BOOLEAN NOT NULL DEFAULT FALSE,
		managed_teams VARCHAR(50)
	);`,
	`CREATE TABLE IF NOT EXISTS operation_member_standby (
		datetime TIMESTAMP NOT NULL,
		member_id VARCHAR(50) NOT NULL REFERENCES operation_member(member_id) ON DELETE CASCADE,
		id SERIAL PRIMARY KEY
	);`,
	// Additive, same discipline as backend/src/app.py's init_db(): this
	// column may not exist yet if a prior EnsureSchema run (or a stale
	// disposable container reused across sessions) created the table
	// before this column was added to the CREATE TABLE statement above.
	`ALTER TABLE operation_member_standby ADD COLUMN IF NOT EXISTS team_id VARCHAR(50);`,
	`ALTER TABLE operation_member_standby ADD COLUMN IF NOT EXISTS area_id VARCHAR(50);`,
	`CREATE TABLE IF NOT EXISTS smart_contract_projects (
		project_id VARCHAR(64) PRIMARY KEY,
		project_code VARCHAR(80) NOT NULL UNIQUE,
		name VARCHAR(200) NOT NULL,
		purpose TEXT NOT NULL,
		project_manager VARCHAR(150) NOT NULL,
		business_owner VARCHAR(150),
		technical_owner VARCHAR(150),
		owning_team VARCHAR(100),
		cost_center VARCHAR(100),
		priority VARCHAR(30) NOT NULL DEFAULT 'medium',
		lifecycle_status VARCHAR(50) NOT NULL DEFAULT 'draft',
		deployment_model VARCHAR(30) NOT NULL DEFAULT 'cloud',
		environments JSONB NOT NULL DEFAULT '[]'::jsonb,
		created_by VARCHAR(150) NOT NULL,
		created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP
	);`,
	`CREATE TABLE IF NOT EXISTS sc_iac_unit_inputs (
		project VARCHAR(96) NOT NULL,
		environment VARCHAR(96) NOT NULL,
		target VARCHAR(96) NOT NULL,
		stack VARCHAR(96) NOT NULL,
		revision BIGINT NOT NULL CHECK (revision > 0),
		input_values JSONB NOT NULL DEFAULT '{}'::jsonb,
		digest VARCHAR(64) NOT NULL,
		updated_by VARCHAR(150) NOT NULL,
		created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		PRIMARY KEY (project, environment, target, stack)
	);`,
	`CREATE TABLE IF NOT EXISTS sc_iac_option_catalog (
		provider VARCHAR(32) NOT NULL,
		catalog_key VARCHAR(64) NOT NULL,
		value VARCHAR(128) NOT NULL,
		label VARCHAR(160) NOT NULL DEFAULT '',
		sort_order INTEGER NOT NULL DEFAULT 0,
		active BOOLEAN NOT NULL DEFAULT TRUE,
		vcpu NUMERIC(6,2),
		memory_gb NUMERIC(8,2),
		created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		PRIMARY KEY (provider, catalog_key, value)
	);`,
	`CREATE TABLE IF NOT EXISTS sc_iac_unit_input_history (
		history_id SERIAL PRIMARY KEY,
		project VARCHAR(96) NOT NULL,
		environment VARCHAR(96) NOT NULL,
		target VARCHAR(96) NOT NULL,
		stack VARCHAR(96) NOT NULL,
		revision BIGINT NOT NULL,
		input_values JSONB NOT NULL,
		digest VARCHAR(64) NOT NULL,
		changed_keys JSONB NOT NULL DEFAULT '[]'::jsonb,
		updated_by VARCHAR(150) NOT NULL,
		created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		UNIQUE (project, environment, target, stack, revision)
	);`,
	`CREATE TABLE IF NOT EXISTS project_repositories (
		repository_id SERIAL PRIMARY KEY,
		project_id VARCHAR(64) NOT NULL REFERENCES smart_contract_projects(project_id) ON DELETE CASCADE,
		repository_exists BOOLEAN NOT NULL DEFAULT FALSE,
		provider VARCHAR(50) NOT NULL DEFAULT 'tfs',
		repository_url TEXT,
		default_branch VARCHAR(150),
		terraform_path TEXT,
		ansible_path TEXT,
		created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		source VARCHAR(50) NOT NULL DEFAULT 'manual',
		constellation_project_id VARCHAR(150),
		constellation_project_name VARCHAR(200),
		tfs_collection VARCHAR(150),
		UNIQUE(project_id)
	);`,
	`CREATE TABLE IF NOT EXISTS sc_cloud_accounts (
		cloud_account_id VARCHAR(64) PRIMARY KEY,
		provider VARCHAR(30) NOT NULL,
		account_identifier VARCHAR(200) NOT NULL,
		display_name VARCHAR(200) NOT NULL,
		description TEXT NOT NULL DEFAULT '',
		credential_path TEXT NOT NULL,
		default_region VARCHAR(100) NOT NULL DEFAULT '',
		allowed_environments JSONB NOT NULL DEFAULT '[]'::jsonb,
		active BOOLEAN NOT NULL DEFAULT TRUE,
		created_by VARCHAR(150) NOT NULL DEFAULT '',
		created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		UNIQUE (provider, account_identifier),
		CHECK (provider IN ('aws', 'azure', 'gcp', 'onprem')),
		CHECK (credential_path LIKE 'smart-contract/data/accounts/%')
	);`,
	`CREATE TABLE IF NOT EXISTS project_infrastructure_specs (
		spec_id SERIAL PRIMARY KEY,
		project_id VARCHAR(64) NOT NULL REFERENCES smart_contract_projects(project_id) ON DELETE CASCADE,
		specification JSONB NOT NULL DEFAULT '{}'::jsonb,
		created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		UNIQUE(project_id)
	);`,
	`CREATE TABLE IF NOT EXISTS audit_events (
		audit_event_id SERIAL PRIMARY KEY,
		domain VARCHAR(80) NOT NULL,
		entity_id VARCHAR(100) NOT NULL,
		action VARCHAR(100) NOT NULL,
		actor VARCHAR(150) NOT NULL,
		details JSONB NOT NULL DEFAULT '{}'::jsonb,
		created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP
	);`,
	// The remaining tables below are read unconditionally by
	// ProjectSQLRepository.GetProjectDetail (cloud targets, service
	// selections, delivery plan, delivery plan approval tracks, execution
	// request), so they must exist even though this helper's tests don't
	// write to all of them yet.
	`CREATE TABLE IF NOT EXISTS project_cloud_targets (
		cloud_target_id SERIAL PRIMARY KEY,
		project_id VARCHAR(64) NOT NULL REFERENCES smart_contract_projects(project_id) ON DELETE CASCADE,
		provider VARCHAR(30) NOT NULL,
		account_reference VARCHAR(200),
		region VARCHAR(100),
		environment VARCHAR(30) NOT NULL,
		network_reference VARCHAR(200),
		created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP
	);`,
	// Added additively, mirroring services/migrations/smart_contract_cloud_accounts.sql:
	// the original column stays and the reference is what the application writes.
	`ALTER TABLE project_cloud_targets ADD COLUMN IF NOT EXISTS cloud_account_id VARCHAR(64) REFERENCES sc_cloud_accounts(cloud_account_id);`,
	// Mirrors services/migrations/smart_contract_project_cloud_targets.sql: the
	// placement the modules need, provider-shaped and holding no credential.
	`ALTER TABLE project_cloud_targets ADD COLUMN IF NOT EXISTS network_config JSONB NOT NULL DEFAULT '{}'::jsonb;`,
	// The provider check is widened for the on-premises platforms, exactly as
	// the migration does it. Without this an account for any of them cannot be
	// registered, which is a constraint failure rather than anything an
	// administrator could read.
	// Mirrors services/migrations/smart_contract_provider_availability.sql.
	`CREATE TABLE IF NOT EXISTS sc_provider_availability (
		provider VARCHAR(30) PRIMARY KEY,
		enabled BOOLEAN NOT NULL DEFAULT FALSE,
		updated_by VARCHAR(150) NOT NULL DEFAULT 'system',
		updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP
	);`,
	`INSERT INTO sc_provider_availability (provider, enabled, updated_by) VALUES
		('aws', TRUE, 'system'), ('azure', TRUE, 'system'), ('gcp', TRUE, 'system'),
		('vsphere', FALSE, 'system'), ('proxmox', FALSE, 'system'),
		('openstack', FALSE, 'system'), ('hyperv', FALSE, 'system')
	 ON CONFLICT (provider) DO NOTHING;`,
	// Mirrors services/migrations/identity_sessions.sql. Holds a hash of the
	// bearer token, never the token.
	// Deleting a team clears its menu permissions, so a helper without this
	// table fails every team-write test with "relation does not exist" rather
	// than with anything about the behaviour under test.
	`CREATE TABLE IF NOT EXISTS team_menu_permissions (
		team_id VARCHAR(50) NOT NULL,
		menu_id VARCHAR(50) NOT NULL,
		allowed BOOLEAN NOT NULL DEFAULT TRUE,
		PRIMARY KEY (team_id, menu_id)
	);`,
	`CREATE TABLE IF NOT EXISTS team_console_access (
		team_id VARCHAR(50) PRIMARY KEY,
		allowed BOOLEAN NOT NULL DEFAULT FALSE
	);`,
	`CREATE TABLE IF NOT EXISTS role_menu_permissions (
		role_level VARCHAR(50) NOT NULL,
		menu_id VARCHAR(50) NOT NULL,
		allowed BOOLEAN NOT NULL DEFAULT TRUE,
		PRIMARY KEY (role_level, menu_id)
	);`,
	`CREATE TABLE IF NOT EXISTS identity_sessions (
		token_hash CHAR(64) PRIMARY KEY,
		subject VARCHAR(150) NOT NULL DEFAULT '',
		payload JSONB NOT NULL DEFAULT '{}'::jsonb,
		issued_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		last_seen_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		expires_at TIMESTAMP NOT NULL
	);`,
	`ALTER TABLE sc_cloud_accounts DROP CONSTRAINT IF EXISTS sc_cloud_accounts_provider_check;`,
	`ALTER TABLE sc_cloud_accounts ADD CONSTRAINT sc_cloud_accounts_provider_check
		CHECK (provider IN ('aws', 'azure', 'gcp', 'onprem', 'vsphere', 'proxmox', 'openstack', 'hyperv'));`,
	`CREATE TABLE IF NOT EXISTS iac_blueprints (
		blueprint_id VARCHAR(100) PRIMARY KEY,
		name VARCHAR(150) NOT NULL,
		provider VARCHAR(30) NOT NULL,
		service_category VARCHAR(100) NOT NULL,
		description TEXT,
		active BOOLEAN NOT NULL DEFAULT TRUE,
		created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP
	);`,
	`CREATE TABLE IF NOT EXISTS iac_blueprint_versions (
		blueprint_version_id SERIAL PRIMARY KEY,
		blueprint_id VARCHAR(100) NOT NULL REFERENCES iac_blueprints(blueprint_id) ON DELETE CASCADE,
		version VARCHAR(50) NOT NULL,
		catalog_path TEXT NOT NULL,
		input_schema JSONB NOT NULL DEFAULT '{}'::jsonb,
		policy_metadata JSONB NOT NULL DEFAULT '{}'::jsonb,
		is_current BOOLEAN NOT NULL DEFAULT TRUE,
		provider VARCHAR(30) NOT NULL DEFAULT 'aws',
		registered_by VARCHAR(150) NOT NULL DEFAULT '',
		created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		UNIQUE(blueprint_id, version)
	);`,
	`CREATE TABLE IF NOT EXISTS project_service_selections (
		selection_id SERIAL PRIMARY KEY,
		project_id VARCHAR(64) NOT NULL REFERENCES smart_contract_projects(project_id) ON DELETE CASCADE,
		blueprint_id VARCHAR(100) REFERENCES iac_blueprints(blueprint_id),
		blueprint_version VARCHAR(50),
		service_name VARCHAR(150) NOT NULL,
		configuration JSONB NOT NULL DEFAULT '{}'::jsonb,
		created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP
	);`,
	`CREATE TABLE IF NOT EXISTS smart_contract_delivery_plans (
		delivery_plan_id SERIAL PRIMARY KEY,
		project_id VARCHAR(64) NOT NULL REFERENCES smart_contract_projects(project_id) ON DELETE CASCADE,
		status VARCHAR(50) NOT NULL DEFAULT 'ready_for_approval',
		plan JSONB NOT NULL DEFAULT '{}'::jsonb,
		assessment JSONB NOT NULL DEFAULT '{}'::jsonb,
		generated_by VARCHAR(150) NOT NULL,
		generated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		llm_evaluation JSONB,
		llm_evaluated_at TIMESTAMP,
		approval_status VARCHAR(50) NOT NULL DEFAULT 'not_requested',
		approval_notes TEXT,
		approval_decided_by VARCHAR(150),
		approval_decided_at TIMESTAMP,
		invalidated_at TIMESTAMP,
		invalidation_reason TEXT,
		UNIQUE(project_id)
	);`,
	`CREATE TABLE IF NOT EXISTS smart_contract_delivery_plan_approvals (
		delivery_plan_approval_id SERIAL PRIMARY KEY,
		project_id VARCHAR(64) NOT NULL REFERENCES smart_contract_projects(project_id) ON DELETE CASCADE,
		approval_role VARCHAR(50) NOT NULL,
		status VARCHAR(50) NOT NULL DEFAULT 'pending',
		notes TEXT,
		decided_by VARCHAR(150),
		decided_at TIMESTAMP,
		notification_status VARCHAR(50) NOT NULL DEFAULT 'not_sent',
		notification_sent_at TIMESTAMP,
		notification_error TEXT,
		action_token_hash VARCHAR(128),
		action_token_expires_at TIMESTAMP,
		updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		CHECK (approval_role IN ('lab_leader', 'infra_leader', 'developer_leader')),
		CHECK (status IN ('pending', 'approved', 'changes_requested', 'invalidated')),
		UNIQUE(project_id, approval_role)
	);`,
	`CREATE TABLE IF NOT EXISTS smart_contract_execution_requests (
		execution_request_id SERIAL PRIMARY KEY,
		project_id VARCHAR(64) NOT NULL REFERENCES smart_contract_projects(project_id) ON DELETE CASCADE,
		status VARCHAR(50) NOT NULL DEFAULT 'preflight_required',
		plan_snapshot JSONB NOT NULL DEFAULT '{}'::jsonb,
		preflight JSONB NOT NULL DEFAULT '{}'::jsonb,
		requested_by VARCHAR(150) NOT NULL,
		requested_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		UNIQUE(project_id)
	);`,
	// The three tables below back the Smart Contract secret/artifact
	// reference upsert routes, the execution preflight computation, and the
	// admin platform-settings route. DDL is copied verbatim from
	// backend/src/app.py's init_db() (smart_contract_secret_references,
	// smart_contract_artifact_references, smart_contract_platform_settings).
	`CREATE TABLE IF NOT EXISTS smart_contract_secret_references (
		secret_reference_id SERIAL PRIMARY KEY,
		project_id VARCHAR(64) NOT NULL REFERENCES smart_contract_projects(project_id) ON DELETE CASCADE,
		scope_environment VARCHAR(30) NOT NULL DEFAULT 'shared',
		reference_name VARCHAR(100) NOT NULL,
		vault_path TEXT NOT NULL,
		secret_version VARCHAR(100),
		status VARCHAR(30) NOT NULL DEFAULT 'bound',
		created_by VARCHAR(150) NOT NULL,
		created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		-- Matches services/migrations/init_db.py, which widened this list in an
		-- additive migration. Keeping the narrow original here made the harness
		-- reject environments production accepts.
		CHECK (scope_environment IN ('shared', 'dev', 'qa', 'uat', 'utt', 'staging', 'prod', 'preprod', 'trn', 'prod', 'production')),
		CHECK (vault_path LIKE 'smart-contract/data/projects/%'),
		CHECK (status IN ('bound', 'revoked')),
		UNIQUE(project_id, scope_environment, reference_name)
	);`,
	`CREATE TABLE IF NOT EXISTS smart_contract_artifact_references (
		artifact_reference_id SERIAL PRIMARY KEY,
		project_id VARCHAR(64) NOT NULL REFERENCES smart_contract_projects(project_id) ON DELETE CASCADE,
		scope_environment VARCHAR(30) NOT NULL DEFAULT 'shared',
		artifact_type VARCHAR(100) NOT NULL,
		bucket_name VARCHAR(100) NOT NULL DEFAULT 'smart-contract-tfstate',
		object_key TEXT NOT NULL,
		content_sha256 VARCHAR(128),
		status VARCHAR(30) NOT NULL DEFAULT 'registered',
		created_by VARCHAR(150) NOT NULL,
		created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		-- Matches services/migrations/init_db.py, which widened this list in an
		-- additive migration. Keeping the narrow original here made the harness
		-- reject environments production accepts.
		CHECK (scope_environment IN ('shared', 'dev', 'qa', 'uat', 'utt', 'staging', 'prod', 'preprod', 'trn', 'prod', 'production')),
		CHECK (bucket_name = 'smart-contract-tfstate'),
		CHECK (object_key LIKE 'projects/%'),
		CHECK (status IN ('registered', 'archived')),
		UNIQUE(project_id, scope_environment, artifact_type, object_key)
	);`,
	`CREATE TABLE IF NOT EXISTS smart_contract_platform_settings (
		settings_key VARCHAR(50) PRIMARY KEY,
		configuration JSONB NOT NULL DEFAULT '{}'::jsonb,
		updated_by VARCHAR(150) NOT NULL DEFAULT 'system',
		created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
		updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP
	);`,
	// Applied unconditionally so a database created before this list was
	// widened is brought up to date, exactly as the production migration does.
	`ALTER TABLE smart_contract_secret_references DROP CONSTRAINT IF EXISTS smart_contract_secret_references_scope_environment_check;`,
	`ALTER TABLE smart_contract_secret_references ADD CONSTRAINT smart_contract_secret_references_scope_environment_check CHECK (scope_environment IN ('shared', 'dev', 'qa', 'uat', 'utt', 'staging', 'prod', 'preprod', 'trn', 'prod', 'production'));`,
	`ALTER TABLE smart_contract_artifact_references DROP CONSTRAINT IF EXISTS smart_contract_artifact_references_scope_environment_check;`,
	`ALTER TABLE smart_contract_artifact_references ADD CONSTRAINT smart_contract_artifact_references_scope_environment_check CHECK (scope_environment IN ('shared', 'dev', 'qa', 'uat', 'utt', 'staging', 'prod', 'preprod', 'trn', 'prod', 'production'));`,
}

// truncateStatements empties every table this helper owns, in
// child-before-parent order, so each test starts from a clean slate without
// dropping/recreating tables (cheaper, and avoids racing concurrent tests
// against the same disposable container).
var truncateStatements = []string{
	`TRUNCATE TABLE smart_contract_platform_settings RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE smart_contract_secret_references RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE smart_contract_artifact_references RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE audit_events RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE smart_contract_execution_requests RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE smart_contract_delivery_plan_approvals RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE sc_iac_unit_input_history RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE sc_iac_unit_inputs RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE sc_iac_option_catalog RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE smart_contract_delivery_plans RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE project_service_selections RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE team_console_access RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE team_menu_permissions RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE role_menu_permissions RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE identity_sessions RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE sc_provider_availability RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE sc_cloud_accounts RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE iac_blueprint_versions RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE iac_blueprints RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE project_cloud_targets RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE project_infrastructure_specs RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE project_repositories RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE smart_contract_projects RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE operation_member_standby RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE operation_member RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE operation_team_area RESTART IDENTITY CASCADE;`,
	`TRUNCATE TABLE operation_team RESTART IDENTITY CASCADE;`,
}

// EnsureSchema creates (idempotently) the reduced schema subset described
// above. Safe to call once per test process or once per test; CREATE TABLE
// IF NOT EXISTS makes repeated calls cheap no-ops after the first.
func EnsureSchema(t *testing.T, db *sql.DB) {
	t.Helper()
	for _, statement := range schemaStatements {
		if _, err := db.Exec(statement); err != nil {
			t.Fatalf("schema setup failed for statement %q: %v", statement, err)
		}
	}
}

// ResetData truncates every table this helper owns so tests can run
// independently and be rerun without manual cleanup. Call this at the start
// of every integration test (after EnsureSchema) rather than relying on
// unique keys alone.
func ResetData(t *testing.T, db *sql.DB) {
	t.Helper()
	for _, statement := range truncateStatements {
		if _, err := db.Exec(statement); err != nil {
			t.Fatalf("data reset failed for statement %q: %v", statement, err)
		}
	}
}

// BeginTx starts a real transaction against db. Kept as a thin helper so
// each consuming package can wrap the returned *sql.Tx in its own narrow
// SQLWriteConnection-shaped adapter without this package needing to import
// internal/operations or internal/smartcontract (which would risk a test
// helper accidentally becoming a production dependency).
func BeginTx(ctx context.Context, t *testing.T, db *sql.DB) *sql.Tx {
	t.Helper()
	tx, err := db.BeginTx(ctx, nil)
	if err != nil {
		t.Fatalf("BeginTx: %v", err)
	}
	return tx
}

// SetupDB is the common entrypoint most integration tests need: skip if
// unconfigured, open a real connection, ensure schema, reset data, and
// register cleanup to close the DB. Returns nil (and skips) if
// ARTEMIS_TEST_PG_HOST is unset.
func SetupDB(t *testing.T) *sql.DB {
	t.Helper()
	cfg := SkipUnlessConfigured(t)
	db := OpenDB(t, cfg)
	t.Cleanup(func() { db.Close() })
	EnsureSchema(t, db)
	ResetData(t, db)
	return db
}
