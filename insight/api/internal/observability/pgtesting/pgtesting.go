// Package pgtesting is a test-only helper (never imported by production
// code) that opens the disposable Postgres used by this repo's integration
// tests. It never touches production data or credentials: every caller is
// gated by the ARTEMIS_TEST_PG_* environment variables and skips cleanly when
// they are unset.
package pgtesting

import (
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
		User:     EnvOrDefault("ARTEMIS_TEST_PG_USER", "artemis"),
		Password: EnvOrDefault("ARTEMIS_TEST_PG_PASSWORD", "artemis"),
		DBName:   EnvOrDefault("ARTEMIS_TEST_PG_DBNAME", "artemis"),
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
