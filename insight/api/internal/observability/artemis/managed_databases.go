package artemis

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"crypto/x509"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"encoding/pem"
	"errors"
	"fmt"
	"regexp"
	"strings"
	"time"
	"unicode"
)

// Managed databases (phase 17.3d): an administrator enters a database's
// address and a user in Artemis Insight and the cluster's agent monitors it,
// with no Secret or chart value to change. Passwords are sealed to the
// cluster's agent key (dbseal.go) before they are stored: core-api keeps only
// boxes it cannot open.
//
// Two ways in:
//   - existing: the user is a monitoring user the DBA already made; the agent
//     connects with it and its setup check lists what is missing.
//   - admin: the user is an administrator; core-api makes a random password
//     for artemis_monitor, and the agent, once, creates artemis_monitor with the
//     grants of docs/dbm/*-setup.sql. When it reports the setup done, the
//     administrator's box is deleted.

// ErrInvalidDatabase is a field the form must fix.
var ErrInvalidDatabase = errors.New("invalid database")

func invalidDB(format string, args ...any) error {
	return fmt.Errorf("%w: %s", ErrInvalidDatabase, fmt.Sprintf(format, args...))
}

// Engines and their default ports.
var databaseEngines = map[string]int{"postgres": 5432, "mysql": 3306, "mssql": 1433}

const (
	DatabaseModeExisting = "existing"
	DatabaseModeAdmin    = "admin"
	// MonitorUser is the user the admin mode creates.
	MonitorUser         = "artemis_monitor"
	maxManagedDatabases = 200
	// maxDatabaseCA holds a regional CA bundle (Amazon RDS) with room to spare.
	maxDatabaseCA = 32 << 10
)

var (
	databaseHost = regexp.MustCompile(`^[A-Za-z0-9]([A-Za-z0-9.-]{0,251}[A-Za-z0-9])?$`)
	databaseName = regexp.MustCompile(`^[A-Za-z0-9_$-]{1,128}$`)
	databaseUser = regexp.MustCompile(`^[A-Za-z0-9_.@$\\-]{1,128}$`)
	managedName  = regexp.MustCompile(`^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$`)
)

// ManagedDatabaseInput is the form. Password is the monitoring user's
// (existing) or the administrator's (admin); it is never stored as is.
type ManagedDatabaseInput struct {
	Cluster  string `json:"cluster"`
	Project  string `json:"project"`
	Name     string `json:"name"`
	Engine   string `json:"engine"`
	Host     string `json:"host"`
	Port     int    `json:"port"`
	Database string `json:"database"`
	TLS      bool   `json:"tls"`
	// TLSVerify asks for the server's certificate and host name to be
	// verified (public roots, or TLSCA); off, TLS encrypts without verifying, as
	// libpq's sslmode=require (AlloyDB, Cloud SQL: self-signed).
	TLSVerify bool `json:"tls_verify"`
	// TLSCA is the PEM certificate of the CA that signed the server's, when it
	// is not a public one. Certificates are public, so it is stored as is.
	TLSCA    string `json:"tls_ca"`
	Mode     string `json:"mode"`
	Username string `json:"username"`
	Password string `json:"password"`
}

// Valid checks the form and fills defaults.
func (in *ManagedDatabaseInput) Valid() error { return in.validate(true) }

// ValidEdit is Valid for an edit, where an empty password keeps the saved one.
func (in *ManagedDatabaseInput) ValidEdit() error { return in.validate(false) }

func (in *ManagedDatabaseInput) validate(passwordRequired bool) error {
	in.Name, in.Host, in.Database, in.Username = strings.TrimSpace(in.Name), strings.TrimSpace(in.Host), strings.TrimSpace(in.Database), strings.TrimSpace(in.Username)
	port, ok := databaseEngines[in.Engine]
	switch {
	case !ok:
		return invalidDB("the engine is PostgreSQL, MySQL or SQL Server")
	case !labelValue.MatchString(in.Cluster) || strings.Contains(in.Cluster, "/") || (in.Project != "" && !labelValue.MatchString(in.Project)):
		return invalidDB("unknown workspace")
	case !instanceName.MatchString(in.Name):
		return invalidDB("a name is 1 to 63 lowercase letters, digits and -")
	case !databaseHost.MatchString(in.Host) || strings.Contains(in.Host, ".."):
		return invalidDB("the host is a DNS name or an IPv4 address")
	case in.Port < 0 || in.Port > 65535:
		return invalidDB("the port is 1 to 65535")
	case in.Database != "" && !databaseName.MatchString(in.Database):
		return invalidDB("the database name is letters, digits, _ $ and -")
	case in.Mode != DatabaseModeExisting && in.Mode != DatabaseModeAdmin:
		return invalidDB("choose whether the user is a monitoring user or an administrator")
	case !databaseUser.MatchString(in.Username):
		return invalidDB("the user is letters, digits and _ . @ $ - \\")
	case (passwordRequired && in.Password == "") || len(in.Password) > 256 || strings.IndexFunc(in.Password, unicode.IsControl) >= 0:
		return invalidDB("the password is 1 to 256 characters with no control characters")
	}
	if in.Port == 0 {
		in.Port = port
	}
	if in.Database == "" && in.Engine == "postgres" {
		in.Database = "postgres"
	}
	if in.Engine == "mysql" && in.TLS {
		return invalidDB("the agent cannot reach MySQL over TLS yet; turn TLS off or use a monitoring path without it")
	}
	if !in.TLS {
		// Nothing to verify on a plain connection.
		in.TLSVerify = false
	}
	if !in.TLSVerify {
		in.TLSCA = ""
	}
	ca, err := databaseCA(in.TLSCA)
	if err != nil {
		return err
	}
	in.TLSCA = ca
	if in.Engine == "mysql" && in.Database == "" {
		return invalidDB("MySQL needs the schema to monitor (its plans are read there)")
	}
	if in.Mode == DatabaseModeAdmin && strings.EqualFold(in.Username, MonitorUser) {
		return invalidDB("the administrator cannot be %s itself", MonitorUser)
	}
	return nil
}

// databaseCA checks pasted PEM and returns only its certificates. A private key
// pasted along is refused rather than dropped, so nobody thinks it was needed.
func databaseCA(text string) (string, error) {
	if strings.TrimSpace(text) == "" {
		return "", nil
	}
	if len(text) > maxDatabaseCA {
		return "", invalidDB("the CA certificate is at most %d KB; paste only the CA that signed this server's certificate", maxDatabaseCA>>10)
	}
	var out strings.Builder
	for rest := []byte(text); ; {
		var block *pem.Block
		if block, rest = pem.Decode(rest); block == nil {
			break
		}
		if block.Type != "CERTIFICATE" {
			return "", invalidDB("paste only certificates as the CA, never a private key")
		}
		if _, err := x509.ParseCertificate(block.Bytes); err != nil {
			return "", invalidDB("the CA certificate cannot be read")
		}
		out.Write(pem.EncodeToMemory(&pem.Block{Type: block.Type, Bytes: block.Bytes}))
	}
	if out.Len() == 0 {
		return "", invalidDB("the CA certificate is PEM text that starts with -----BEGIN CERTIFICATE-----")
	}
	return out.String(), nil
}

// ManagedDatabase is a database as administrators see it: no box, ever.
type ManagedDatabase struct {
	ID        int64  `json:"id"`
	Cluster   string `json:"cluster"`
	Project   string `json:"project"`
	Name      string `json:"name"`
	Engine    string `json:"engine"`
	Host      string `json:"host"`
	Port      int    `json:"port"`
	Database  string `json:"database"`
	TLS       bool   `json:"tls"`
	TLSVerify bool   `json:"tls_verify"`
	TLSCA     string `json:"tls_ca"`
	Username  string `json:"username"`
	// AdminUser is set while the admin-mode setup has not been done.
	AdminUser string `json:"admin_user"`
	// KeyCurrent is false when the cluster's agent key changed since the
	// password was sealed (a new install): the password must be entered again.
	KeyCurrent bool       `json:"key_current"`
	Status     string     `json:"status"`
	Message    string     `json:"message"`
	CheckedAt  *time.Time `json:"checked_at"`
	CreatedBy  string     `json:"created_by"`
	CreatedAt  time.Time  `json:"created_at"`
}

// AgentDatabase is a database as its cluster's agent receives it.
type AgentDatabase struct {
	ID       int64  `json:"id"`
	Name     string `json:"name"`
	Project  string `json:"project"`
	Engine   string `json:"engine"`
	Host     string `json:"host"`
	Port     int    `json:"port"`
	Database string `json:"database"`
	TLS      bool   `json:"tls"`
	// TLSVerify is read by agents with the sslmode=require change; older
	// ones ignore it and verify whenever TLS is on.
	TLSVerify bool `json:"tls_verify"`
	// TLSCA needs an agent that reads it; an older one verifies against the
	// public roots, so it refuses the server rather than trusting it.
	TLSCA     string     `json:"tls_ca,omitempty"`
	User      string     `json:"user"`
	Password  SealedBox  `json:"password"`
	AdminUser string     `json:"admin_user,omitempty"`
	Admin     *SealedBox `json:"admin,omitempty"`
}

// DatabasesAnswer is the cluster's list; older controllers ignore it.
type DatabasesAnswer struct {
	Revision string          `json:"revision"`
	Items    []AgentDatabase `json:"items"`
}

// DatabaseReport is what the agent reports per database.
type DatabaseReport struct {
	ID        int64  `json:"id"`
	State     string `json:"state"`
	Message   string `json:"message"`
	SetupDone bool   `json:"setup_done"`
}

// SealAAD binds a box to its cluster, entry and field; the agent builds the same.
func SealAAD(cluster string, id int64, field string) string {
	return fmt.Sprintf("%s/%d/%s", cluster, id, field)
}

// ManagedDatabasesSchema is the 17.3d tables, run with the rest of Schema.
var ManagedDatabasesSchema = []string{
	`CREATE TABLE IF NOT EXISTS observability.observability_agent_keys (
		cluster VARCHAR(63) PRIMARY KEY,
		point BYTEA NOT NULL,
		fingerprint VARCHAR(32) NOT NULL,
		updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
	);`,
	// kem and hybrid_fingerprint: the agent's ML-KEM key and what a box sealed
	// to both keys is named (dbseal.go); empty for an agent without one.
	`ALTER TABLE observability.observability_agent_keys ADD COLUMN IF NOT EXISTS kem BYTEA NOT NULL DEFAULT ''::bytea;`,
	`ALTER TABLE observability.observability_agent_keys ADD COLUMN IF NOT EXISTS hybrid_fingerprint VARCHAR(32) NOT NULL DEFAULT '';`,
	`CREATE TABLE IF NOT EXISTS observability.observability_managed_databases (
		id BIGSERIAL PRIMARY KEY,
		cluster VARCHAR(63) NOT NULL,
		project VARCHAR(63) NOT NULL DEFAULT '',
		name VARCHAR(63) NOT NULL,
		engine VARCHAR(16) NOT NULL,
		host VARCHAR(253) NOT NULL,
		port INTEGER NOT NULL,
		database VARCHAR(128) NOT NULL DEFAULT '',
		tls BOOLEAN NOT NULL DEFAULT FALSE,
		username VARCHAR(128) NOT NULL,
		password JSONB NOT NULL,
		admin_user VARCHAR(128) NOT NULL DEFAULT '',
		admin_password JSONB,
		key_fingerprint VARCHAR(32) NOT NULL,
		status VARCHAR(16) NOT NULL DEFAULT 'waiting',
		message VARCHAR(1000) NOT NULL DEFAULT '',
		checked_at TIMESTAMP WITH TIME ZONE,
		created_by VARCHAR(255) NOT NULL,
		created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		UNIQUE (cluster, name)
	);`,
	// tls_verify: a database saved before it keeps what the agent did then
	// (TLS on was verified), so the column is filled from tls once, when added.
	`DO $$
	BEGIN
		IF NOT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema = 'observability'
			AND table_name = 'observability_managed_databases' AND column_name = 'tls_verify') THEN
			ALTER TABLE observability.observability_managed_databases ADD COLUMN tls_verify BOOLEAN NOT NULL DEFAULT FALSE;
			UPDATE observability.observability_managed_databases SET tls_verify = tls;
		END IF;
	END $$;`,
	`ALTER TABLE observability.observability_managed_databases ADD COLUMN IF NOT EXISTS tls_ca TEXT NOT NULL DEFAULT '';`,
}

// rememberAgentKey keeps the cluster's public keys, written only when they
// changed. An agent that announces no ML-KEM key (an older one, put back) has
// the stored one forgotten, so what is sealed next is something it opens.
func (a *SQLAdapter) rememberAgentKey(ctx context.Context, cluster, certPEM string, report AgentReport) error {
	point, err := agentPoint(certPEM, report.SealPoint)
	if err != nil {
		return nil
	}
	key, hybrid := AgentKey{Point: point, KEM: agentKEMKey(report.KEMKey)}, ""
	if len(key.KEM) > 0 {
		hybrid = key.Fingerprint()
	} else {
		key.KEM = []byte{}
	}
	_, err = a.db.ExecContext(ctx, `INSERT INTO observability.observability_agent_keys (cluster, point, fingerprint, kem, hybrid_fingerprint)
		VALUES ($1, $2, $3, $4, $5)
		ON CONFLICT (cluster) DO UPDATE SET point = EXCLUDED.point, fingerprint = EXCLUDED.fingerprint,
			kem = EXCLUDED.kem, hybrid_fingerprint = EXCLUDED.hybrid_fingerprint, updated_at = NOW()
		WHERE (observability.observability_agent_keys.fingerprint, observability.observability_agent_keys.hybrid_fingerprint)
			IS DISTINCT FROM (EXCLUDED.fingerprint, EXCLUDED.hybrid_fingerprint)`, cluster, point, KeyFingerprint(point), key.KEM, hybrid)
	return err
}

func (a *SQLAdapter) agentKey(ctx context.Context, q interface {
	QueryRowContext(context.Context, string, ...any) *sql.Row
}, cluster string) (AgentKey, error) {
	var key AgentKey
	err := q.QueryRowContext(ctx, `SELECT point, kem FROM observability.observability_agent_keys WHERE cluster = $1`, cluster).Scan(&key.Point, &key.KEM)
	if errors.Is(err, sql.ErrNoRows) {
		return AgentKey{}, invalidDB("the agent in %s has not checked in yet; install or update it first", cluster)
	}
	return key, err
}

const managedColumns = `d.id, d.cluster, d.project, d.name, d.engine, d.host, d.port, d.database, d.tls, d.tls_verify, d.tls_ca, d.username, d.admin_user,
	COALESCE(d.key_fingerprint IN (k.fingerprint, k.hybrid_fingerprint), FALSE), d.status, d.message, d.checked_at, d.created_by, d.created_at`

const managedFrom = ` FROM observability.observability_managed_databases d
	LEFT JOIN observability.observability_agent_keys k ON k.cluster = d.cluster`

func scanManaged(row interface{ Scan(...any) error }) (ManagedDatabase, error) {
	var d ManagedDatabase
	var checked sql.NullTime
	err := row.Scan(&d.ID, &d.Cluster, &d.Project, &d.Name, &d.Engine, &d.Host, &d.Port, &d.Database, &d.TLS, &d.TLSVerify, &d.TLSCA, &d.Username, &d.AdminUser,
		&d.KeyCurrent, &d.Status, &d.Message, &checked, &d.CreatedBy, &d.CreatedAt)
	if checked.Valid {
		d.CheckedAt = &checked.Time
	}
	return d, err
}

// ManagedDatabases lists every managed database.
func (a *SQLAdapter) ManagedDatabases(ctx context.Context) ([]ManagedDatabase, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT `+managedColumns+managedFrom+` ORDER BY d.cluster, d.name`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []ManagedDatabase{}
	for rows.Next() {
		d, err := scanManaged(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, d)
	}
	return out, rows.Err()
}

// monitorPassword is a password for artemis_monitor that passes SQL Server's
// CHECK_POLICY (upper, lower, digit) and needs no quoting anywhere.
func monitorPassword() (string, error) {
	const alphabet = "ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789"
	buf := make([]byte, 28)
	if _, err := rand.Read(buf); err != nil {
		return "", err
	}
	out := []byte("Aa9")
	for _, b := range buf {
		out = append(out, alphabet[int(b)%len(alphabet)])
	}
	return string(out), nil
}

// AddManagedDatabase seals the password(s) to the cluster's key and stores
// the entry; in is already Valid.
func (a *SQLAdapter) AddManagedDatabase(ctx context.Context, in ManagedDatabaseInput, by string) (ManagedDatabase, error) {
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return ManagedDatabase{}, err
	}
	defer tx.Rollback()
	var count int
	if err := tx.QueryRowContext(ctx, `SELECT COUNT(*) FROM observability.observability_managed_databases`).Scan(&count); err != nil {
		return ManagedDatabase{}, err
	}
	if count >= maxManagedDatabases {
		return ManagedDatabase{}, invalidDB("there are already %d databases", maxManagedDatabases)
	}
	key, err := a.agentKey(ctx, tx, in.Cluster)
	if err != nil {
		return ManagedDatabase{}, err
	}
	fingerprint := key.Fingerprint()
	var id int64
	err = tx.QueryRowContext(ctx, `INSERT INTO observability.observability_managed_databases
		(cluster, project, name, engine, host, port, database, tls, tls_verify, tls_ca, username, password, key_fingerprint, created_by)
		VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, '', '{}'::jsonb, $11, $12)
		ON CONFLICT (cluster, name) DO NOTHING RETURNING id`,
		in.Cluster, in.Project, in.Name, in.Engine, in.Host, in.Port, in.Database, in.TLS, in.TLSVerify, in.TLSCA, fingerprint, clip(by, 255)).Scan(&id)
	if errors.Is(err, sql.ErrNoRows) {
		return ManagedDatabase{}, invalidDB("%s already has a database named %q", in.Cluster, in.Name)
	}
	if err != nil {
		return ManagedDatabase{}, err
	}
	// The ID is part of what each box is bound to, so sealing waits for it.
	user, sealed, adminUser, adminSealed, err := sealCredentials(in, key, id)
	if err != nil {
		return ManagedDatabase{}, err
	}
	if _, err := tx.ExecContext(ctx, `UPDATE observability.observability_managed_databases
		SET username = $2, password = $3::jsonb, admin_user = $4, admin_password = $5::jsonb WHERE id = $1`,
		id, user, sealed, adminUser, adminSealed); err != nil {
		return ManagedDatabase{}, err
	}
	details, _ := json.Marshal(map[string]any{"engine": in.Engine, "host": in.Host, "port": in.Port, "database": in.Database,
		"tls": in.TLS, "tls_verify": in.TLSVerify, "tls_ca": in.TLSCA != "", "user": user, "mode": in.Mode, "key": fingerprint})
	if _, err := tx.ExecContext(ctx, `INSERT INTO observability.audit_events (domain, entity_id, action, actor, details)
		VALUES ('observability-databases', $1, 'create', $2, $3)`, in.Cluster+"/"+in.Name, clip(by, 255), string(details)); err != nil {
		return ManagedDatabase{}, err
	}
	saved, err := scanManaged(tx.QueryRowContext(ctx, `SELECT `+managedColumns+managedFrom+` WHERE d.id = $1`, id))
	if err != nil {
		return ManagedDatabase{}, err
	}
	return saved, tx.Commit()
}

// sealCredentials makes the boxes for an entry: the monitoring user's
// password and, in admin mode, the administrator's (artemis_monitor then gets
// a new random password, set by the agent's setup).
func sealCredentials(in ManagedDatabaseInput, key AgentKey, id int64) (user, sealed, adminUser string, adminSealed sql.NullString, err error) {
	user, password := in.Username, in.Password
	adminPassword := ""
	if in.Mode == DatabaseModeAdmin {
		adminUser, adminPassword = in.Username, in.Password
		user = MonitorUser
		if password, err = monitorPassword(); err != nil {
			return
		}
	}
	box, err := SealForAgent(password, key, SealAAD(in.Cluster, id, "password"))
	if err != nil {
		return
	}
	encoded, _ := json.Marshal(box)
	sealed = string(encoded)
	if adminPassword != "" {
		adminBox, e := SealForAgent(adminPassword, key, SealAAD(in.Cluster, id, "admin"))
		if e != nil {
			err = e
			return
		}
		a, _ := json.Marshal(adminBox)
		adminSealed = sql.NullString{String: string(a), Valid: true}
	}
	return
}

// UpdateManagedDatabase changes an entry in place; in is already ValidEdit.
// The workspace and engine stay. An empty password keeps the saved boxes,
// which only works for the same monitoring user under the agent key they were
// sealed to; anything else needs the password again. found is false when
// there is no such entry.
func (a *SQLAdapter) UpdateManagedDatabase(ctx context.Context, id int64, in ManagedDatabaseInput, by string) (saved ManagedDatabase, found bool, err error) {
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return ManagedDatabase{}, false, err
	}
	defer tx.Rollback()
	var cluster, project, engine, username, fingerprint string
	err = tx.QueryRowContext(ctx, `SELECT cluster, project, engine, username, key_fingerprint
		FROM observability.observability_managed_databases WHERE id = $1 FOR UPDATE`, id).Scan(&cluster, &project, &engine, &username, &fingerprint)
	if errors.Is(err, sql.ErrNoRows) {
		return ManagedDatabase{}, false, nil
	}
	if err != nil {
		return ManagedDatabase{}, false, err
	}
	if in.Cluster != cluster || in.Project != project {
		return ManagedDatabase{}, true, invalidDB("the workspace cannot change; remove it and add it in the other workspace")
	}
	if in.Engine != engine {
		return ManagedDatabase{}, true, invalidDB("the engine cannot change; remove it and add it again")
	}
	var taken bool
	if err := tx.QueryRowContext(ctx, `SELECT EXISTS (SELECT 1 FROM observability.observability_managed_databases WHERE cluster = $1 AND name = $2 AND id <> $3)`,
		cluster, in.Name, id).Scan(&taken); err != nil {
		return ManagedDatabase{}, true, err
	}
	if taken {
		return ManagedDatabase{}, true, invalidDB("%s already has a database named %q", cluster, in.Name)
	}
	key, err := a.agentKey(ctx, tx, cluster)
	if err != nil {
		return ManagedDatabase{}, true, err
	}
	if in.Password == "" {
		switch {
		case in.Mode != DatabaseModeExisting || !strings.EqualFold(in.Username, username):
			return ManagedDatabase{}, true, invalidDB("enter the password: the user changed")
		case !key.Opens(fingerprint):
			return ManagedDatabase{}, true, invalidDB("enter the password again: the agent in %s was reinstalled since it was saved", cluster)
		}
		_, err = tx.ExecContext(ctx, `UPDATE observability.observability_managed_databases
			SET name = $2, host = $3, port = $4, database = $5, tls = $6, tls_verify = $7, tls_ca = $8, status = 'waiting', message = '', checked_at = NULL WHERE id = $1`,
			id, in.Name, in.Host, in.Port, in.Database, in.TLS, in.TLSVerify, in.TLSCA)
	} else {
		user, sealed, adminUser, adminSealed, e := sealCredentials(in, key, id)
		if e != nil {
			return ManagedDatabase{}, true, e
		}
		_, err = tx.ExecContext(ctx, `UPDATE observability.observability_managed_databases
			SET name = $2, host = $3, port = $4, database = $5, tls = $6, tls_verify = $7, tls_ca = $8, username = $9, password = $10::jsonb, admin_user = $11, admin_password = $12::jsonb,
				key_fingerprint = $13, status = 'waiting', message = '', checked_at = NULL WHERE id = $1`,
			id, in.Name, in.Host, in.Port, in.Database, in.TLS, in.TLSVerify, in.TLSCA, user, sealed, adminUser, adminSealed, key.Fingerprint())
	}
	if err != nil {
		return ManagedDatabase{}, true, err
	}
	details, _ := json.Marshal(map[string]any{"engine": in.Engine, "host": in.Host, "port": in.Port, "database": in.Database,
		"tls": in.TLS, "tls_verify": in.TLSVerify, "tls_ca": in.TLSCA != "", "mode": in.Mode, "new_password": in.Password != ""})
	if _, err := tx.ExecContext(ctx, `INSERT INTO observability.audit_events (domain, entity_id, action, actor, details)
		VALUES ('observability-databases', $1, 'update', $2, $3)`, cluster+"/"+in.Name, clip(by, 255), string(details)); err != nil {
		return ManagedDatabase{}, true, err
	}
	saved, err = scanManaged(tx.QueryRowContext(ctx, `SELECT `+managedColumns+managedFrom+` WHERE d.id = $1`, id))
	if err != nil {
		return ManagedDatabase{}, true, err
	}
	return saved, true, tx.Commit()
}

// DeleteManagedDatabase removes an entry; false when there was none.
func (a *SQLAdapter) DeleteManagedDatabase(ctx context.Context, id int64, by string) (bool, error) {
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return false, err
	}
	defer tx.Rollback()
	var cluster, name string
	err = tx.QueryRowContext(ctx, `DELETE FROM observability.observability_managed_databases WHERE id = $1 RETURNING cluster, name`, id).Scan(&cluster, &name)
	if errors.Is(err, sql.ErrNoRows) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	if _, err := tx.ExecContext(ctx, `INSERT INTO observability.audit_events (domain, entity_id, action, actor, details)
		VALUES ('observability-databases', $1, 'delete', $2, '{}')`, cluster+"/"+name, clip(by, 255)); err != nil {
		return false, err
	}
	return true, tx.Commit()
}

// agentDatabases is the cluster's list for its controller.
func (a *SQLAdapter) agentDatabases(ctx context.Context, cluster string) (*DatabasesAnswer, error) {
	rows, err := a.db.QueryContext(ctx, `SELECT id, project, name, engine, host, port, database, tls, tls_verify, tls_ca, username, password, admin_user, admin_password
		FROM observability.observability_managed_databases WHERE cluster = $1 ORDER BY id`, cluster)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	answer := &DatabasesAnswer{Items: []AgentDatabase{}}
	for rows.Next() {
		var d AgentDatabase
		var password []byte
		var admin sql.NullString
		if err := rows.Scan(&d.ID, &d.Project, &d.Name, &d.Engine, &d.Host, &d.Port, &d.Database, &d.TLS, &d.TLSVerify, &d.TLSCA, &d.User, &password, &d.AdminUser, &admin); err != nil {
			return nil, err
		}
		if err := json.Unmarshal(password, &d.Password); err != nil {
			return nil, err
		}
		if admin.Valid {
			d.Admin = &SealedBox{}
			if err := json.Unmarshal([]byte(admin.String), d.Admin); err != nil {
				return nil, err
			}
		} else {
			d.AdminUser = ""
		}
		answer.Items = append(answer.Items, d)
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	encoded, _ := json.Marshal(answer.Items)
	sum := sha256.Sum256(encoded)
	answer.Revision = hex.EncodeToString(sum[:8])
	return answer, nil
}

var databaseStates = map[string]bool{"ok": true, "error": true, "setup": true}

// databaseReports stores what the agent reports; a setup done drops the
// administrator's box for good.
func (a *SQLAdapter) databaseReports(ctx context.Context, cluster string, reports []DatabaseReport) error {
	for _, r := range reports {
		if !databaseStates[r.State] {
			continue
		}
		message := strings.Map(func(c rune) rune {
			if unicode.IsControl(c) {
				return ' '
			}
			return c
		}, r.Message)
		if _, err := a.db.ExecContext(ctx, `UPDATE observability.observability_managed_databases
			SET status = $3, message = $4, checked_at = NOW(),
				admin_password = CASE WHEN $5 THEN NULL ELSE admin_password END,
				admin_user = CASE WHEN $5 THEN '' ELSE admin_user END
			WHERE cluster = $1 AND id = $2`, cluster, r.ID, r.State, clip(message, 1000), r.SetupDone); err != nil {
			return err
		}
	}
	return nil
}

// DatabasesComponent names the cluster component's requests on the control
// endpoint: it runs the databases, so it fetches them itself and needs no
// Kubernetes object a chart upgrade would have to add.
const DatabasesComponent = "databases"

// databasesAnswer stores the component's reports and the cluster's key and
// returns the cluster's list. A revoked certificate gets nothing.
func (e *Enrollment) databasesAnswer(ctx context.Context, leaf *x509.Certificate, cluster, certPEM string, report AgentReport) (AgentControlAnswer, error) {
	e.store.ensureSchema(ctx)
	revoked, err := e.store.serialRevoked(ctx, certSerial(leaf))
	if err != nil {
		return AgentControlAnswer{}, err
	}
	if revoked {
		return AgentControlAnswer{}, ErrEnrollRefused
	}
	if err := e.store.rememberAgentKey(ctx, cluster, certPEM, report); err != nil {
		return AgentControlAnswer{}, err
	}
	if report.Databases != nil {
		if err := e.store.databaseReports(ctx, cluster, *report.Databases); err != nil {
			return AgentControlAnswer{}, err
		}
	}
	databases, err := e.store.agentDatabases(ctx, cluster)
	if err != nil {
		return AgentControlAnswer{}, err
	}
	return AgentControlAnswer{State: AgentRun, PollSeconds: AgentControlPoll, Databases: databases}, nil
}
