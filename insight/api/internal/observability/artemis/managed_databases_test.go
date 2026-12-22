package artemis

import (
	"context"
	"crypto/aes"
	"crypto/cipher"
	"crypto/ecdh"
	"crypto/ecdsa"
	"crypto/hkdf"
	"crypto/rand"
	"crypto/sha256"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/base64"
	"encoding/json"
	"encoding/pem"
	"errors"
	"math/big"
	"strings"
	"testing"
	"time"

	"artemis-insight/internal/observability/pgtesting"
)

// openBox is the agent's side (src/dbseal.rs), for tests only: core-api
// itself never opens a box.
func openBox(t *testing.T, box SealedBox, key *ecdh.PrivateKey, aad string) (string, error) {
	t.Helper()
	dec := base64.StdEncoding.DecodeString
	epk, _ := dec(box.EPK)
	nonce, _ := dec(box.Nonce)
	ct, _ := dec(box.CT)
	ephemeral, err := ecdh.P256().NewPublicKey(epk)
	if err != nil {
		return "", err
	}
	shared, err := key.ECDH(ephemeral)
	if err != nil {
		return "", err
	}
	salt := append(append([]byte{}, epk...), key.PublicKey().Bytes()...)
	k, _ := hkdf.Key(sha256.New, shared, salt, sealInfo, 32)
	block, _ := aes.NewCipher(k)
	gcm, _ := cipher.NewGCM(block)
	plain, err := gcm.Open(nil, nonce, ct, []byte(aad))
	return string(plain), err
}

func TestSealForAgentBindsTheBox(t *testing.T) {
	key, _ := ecdh.P256().GenerateKey(rand.Reader)
	box, err := SealForAgent("pw;'\"", key.PublicKey().Bytes(), SealAAD("c", 1, "password"))
	if err != nil {
		t.Fatal(err)
	}
	if got, err := openBox(t, box, key, SealAAD("c", 1, "password")); err != nil || got != "pw;'\"" {
		t.Fatalf("open: %q %v", got, err)
	}
	if _, err := openBox(t, box, key, SealAAD("c", 2, "password")); err == nil {
		t.Fatal("a box opened for another entry")
	}
	if _, err := SealForAgent("x", []byte{4, 1, 2}, "a"); !errors.Is(err, ErrNoAgentKey) {
		t.Fatalf("bad point: %v", err)
	}
}

func TestManagedDatabaseInputValid(t *testing.T) {
	good := ManagedDatabaseInput{Cluster: "demo-shop-dev", Name: "orders-db", Engine: "postgres", Host: "10.0.3.11",
		Mode: DatabaseModeExisting, Username: "artemis_monitor", Password: "s3cret;pw"}
	in := good
	if err := in.Valid(); err != nil || in.Port != 5432 || in.Database != "postgres" {
		t.Fatalf("good: %+v %v", in, err)
	}
	bad := map[string]func(*ManagedDatabaseInput){
		"engine":        func(i *ManagedDatabaseInput) { i.Engine = "oracle" },
		"name":          func(i *ManagedDatabaseInput) { i.Name = "Orders DB" },
		"host url":      func(i *ManagedDatabaseInput) { i.Host = "db.example.com/x" },
		"host creds":    func(i *ManagedDatabaseInput) { i.Host = "u:p@db" },
		"port":          func(i *ManagedDatabaseInput) { i.Port = 70000 },
		"mode":          func(i *ManagedDatabaseInput) { i.Mode = "" },
		"user":          func(i *ManagedDatabaseInput) { i.Username = "a b" },
		"empty pw":      func(i *ManagedDatabaseInput) { i.Password = "" },
		"control pw":    func(i *ManagedDatabaseInput) { i.Password = "a\nb" },
		"mysql schema":  func(i *ManagedDatabaseInput) { i.Engine, i.Database = "mysql", "" },
		"admin monitor": func(i *ManagedDatabaseInput) { i.Mode, i.Username = DatabaseModeAdmin, "artemis_monitor" },
		"cluster":       func(i *ManagedDatabaseInput) { i.Cluster = "a/b" },
		"mysql tls":     func(i *ManagedDatabaseInput) { i.Engine, i.Database, i.TLS = "mysql", "shop", true },
	}
	for name, change := range bad {
		in := good
		change(&in)
		if err := in.Valid(); !errors.Is(err, ErrInvalidDatabase) {
			t.Errorf("%s: %v", name, err)
		}
	}
}

func TestManagedDatabaseVerifyNeedsTLS(t *testing.T) {
	in := ManagedDatabaseInput{Cluster: "demo-shop-dev", Name: "orders-db", Engine: "postgres", Host: "10.0.3.12",
		Mode: DatabaseModeExisting, Username: "artemis_monitor", Password: "pw", TLS: true, TLSVerify: true}
	if err := in.Valid(); err != nil || !in.TLS || !in.TLSVerify {
		t.Fatalf("TLS verified: %+v %v", in, err)
	}
	in.TLSVerify = false
	if err := in.Valid(); err != nil || !in.TLS || in.TLSVerify {
		t.Fatalf("TLS without verifying (AlloyDB): %+v %v", in, err)
	}
	// A plain connection has nothing to verify, whatever the form sent.
	in.TLS, in.TLSVerify = false, true
	if err := in.Valid(); err != nil || in.TLSVerify {
		t.Fatalf("plain: %+v %v", in, err)
	}
}

func testCAPEM(t *testing.T) string {
	t.Helper()
	key := newKey(t)
	tmpl := &x509.Certificate{SerialNumber: big.NewInt(1), Subject: pkix.Name{CommonName: "db ca"}, NotAfter: time.Now().Add(time.Hour), IsCA: true, BasicConstraintsValid: true}
	der, err := x509.CreateCertificate(rand.Reader, tmpl, tmpl, key.Public(), key)
	if err != nil {
		t.Fatal(err)
	}
	return string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der}))
}

func TestManagedDatabaseCA(t *testing.T) {
	ca := testCAPEM(t)
	in := ManagedDatabaseInput{Cluster: "demo-shop-dev", Name: "orders-db", Engine: "postgres", Host: "10.0.3.12",
		Mode: DatabaseModeExisting, Username: "artemis_monitor", Password: "pw", TLS: true, TLSVerify: true}
	try := func(text string, verify bool) (string, error) {
		c := in
		c.TLSCA, c.TLSVerify = text, verify
		err := c.Valid()
		return c.TLSCA, err
	}
	if got, err := try("  \n# our CA\n"+ca+ca, true); err != nil || got != ca+ca {
		t.Fatalf("a bundle: %q %v", got, err)
	}
	if got, err := try(ca, false); err != nil || got != "" {
		t.Fatalf("not verifying needs no CA: %q %v", got, err)
	}
	key := string(pem.EncodeToMemory(&pem.Block{Type: "PRIVATE KEY", Bytes: []byte("x")}))
	broken := string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: []byte("x")}))
	for name, text := range map[string]string{"text": "hello", "key": ca + key, "broken": broken, "too long": strings.Repeat(ca, 200)} {
		if _, err := try(text, true); !errors.Is(err, ErrInvalidDatabase) {
			t.Errorf("%s: %v", name, err)
		}
	}
}

func TestMonitorPasswordMeetsPolicy(t *testing.T) {
	pw, err := monitorPassword()
	if err != nil || len(pw) != 31 || strings.ContainsAny(pw, `'"\;`) {
		t.Fatalf("%q %v", pw, err)
	}
}

func TestManagedDatabasesThroughControl(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	ctx := context.Background()
	if _, err := db.ExecContext(ctx, `CREATE SCHEMA IF NOT EXISTS observability; CREATE TABLE IF NOT EXISTS observability.audit_events (
		id BIGSERIAL PRIMARY KEY, domain TEXT, entity_id TEXT, action TEXT, actor TEXT, details TEXT,
		created_at TIMESTAMPTZ DEFAULT NOW())`); err != nil {
		t.Fatal(err)
	}
	store := NewSQLAdapter(db)
	ca, _ := testEnrollCA(t)
	enrollment := NewEnrollment(store, func() (*EnrollCA, error) { return ca, nil })
	const cluster = "dbm-managed-test"
	// A rerun on the same database starts clean.
	store.ensureSchema(ctx)
	if _, err := db.ExecContext(ctx, `DELETE FROM observability.observability_managed_databases WHERE cluster = $1;`, cluster); err != nil {
		t.Fatal(err)
	}
	if _, err := db.ExecContext(ctx, `DELETE FROM observability.observability_agent_keys WHERE cluster = $1`, cluster); err != nil {
		t.Fatal(err)
	}

	in := ManagedDatabaseInput{Cluster: cluster, Name: "orders-db", Engine: "postgres", Host: "db.internal", Mode: DatabaseModeAdmin,
		Username: "postgres", Password: "adm1n;pw"}
	if err := in.Valid(); err != nil {
		t.Fatal(err)
	}
	if _, err := store.AddManagedDatabase(ctx, in, "admin"); !errors.Is(err, ErrInvalidDatabase) {
		t.Fatalf("no agent key yet: %v", err)
	}

	key := newKey(t)
	der, _ := x509.CreateCertificateRequest(rand.Reader, &x509.CertificateRequest{}, key)
	token, _, err := store.CreateEnrollToken(ctx, cluster, "admin", 90)
	if err != nil {
		t.Fatal(err)
	}
	issued, err := enrollment.Enroll(ctx, token, cluster, string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE REQUEST", Bytes: der})), "test")
	if err != nil {
		t.Fatal(err)
	}
	ask := func(report AgentReport) AgentControlAnswer {
		report.Cluster, report.Time, report.State, report.Component = cluster, time.Now().Unix(), AgentRun, DatabasesComponent
		payload, _ := json.Marshal(report)
		sum := sha256.Sum256(payload)
		sig, _ := ecdsa.SignASN1(rand.Reader, key, sum[:])
		answer, err := enrollment.Control(ctx, issued.Certificate, string(payload), base64.StdEncoding.EncodeToString(sig))
		if err != nil {
			t.Fatal(err)
		}
		return answer
	}
	lastSeen := func() string {
		clusters, err := store.AgentClusters(ctx)
		if err != nil {
			t.Fatal(err)
		}
		for _, c := range clusters {
			if c.Cluster == cluster && c.LastSeenAt != nil {
				return c.LastSeenAt.String()
			}
		}
		return ""
	}
	before := lastSeen()
	if answer := ask(AgentReport{}); answer.Databases == nil || len(answer.Databases.Items) != 0 {
		t.Fatalf("empty list: %+v", answer.Databases)
	}
	// The component's request leaves the controller's state alone.
	if after := lastSeen(); after != before {
		t.Fatalf("the databases request checked the controller in: %q -> %q", before, after)
	}

	saved, err := store.AddManagedDatabase(ctx, in, "admin")
	if err != nil {
		t.Fatal(err)
	}
	if saved.Username != MonitorUser || saved.AdminUser != "postgres" || !saved.KeyCurrent || saved.Status != "waiting" {
		t.Fatalf("saved: %+v", saved)
	}
	if _, err := store.AddManagedDatabase(ctx, in, "admin"); !errors.Is(err, ErrInvalidDatabase) {
		t.Fatalf("duplicate: %v", err)
	}
	var stored string
	if err := db.QueryRowContext(ctx, `SELECT password::text || COALESCE(admin_password::text, '') FROM observability.observability_managed_databases WHERE id = $1`, saved.ID).Scan(&stored); err != nil {
		t.Fatal(err)
	}
	if strings.Contains(stored, "adm1n") {
		t.Fatal("the password is stored in clear")
	}

	ecdhKey, _ := key.ECDH()
	answer := ask(AgentReport{})
	if len(answer.Databases.Items) != 1 {
		t.Fatalf("items: %+v", answer.Databases)
	}
	item := answer.Databases.Items[0]
	monitor, err := openBox(t, item.Password, ecdhKey, SealAAD(cluster, item.ID, "password"))
	if err != nil || len(monitor) != 31 {
		t.Fatalf("monitor password: %v", err)
	}
	if item.Admin == nil || item.AdminUser != "postgres" {
		t.Fatalf("admin box missing: %+v", item)
	}
	if admin, err := openBox(t, *item.Admin, ecdhKey, SealAAD(cluster, item.ID, "admin")); err != nil || admin != "adm1n;pw" {
		t.Fatalf("admin password: %v", err)
	}

	reports := []DatabaseReport{{ID: item.ID, State: "ok", Message: "connected\nPostgreSQL 16", SetupDone: true}, {ID: 999999, State: "ok"}}
	answer = ask(AgentReport{Databases: &reports})
	if got := answer.Databases.Items[0]; got.Admin != nil || got.AdminUser != "" {
		t.Fatalf("admin box kept after setup: %+v", got)
	}
	list, err := store.ManagedDatabases(ctx)
	if err != nil {
		t.Fatal(err)
	}
	var found *ManagedDatabase
	for i := range list {
		if list[i].ID == saved.ID {
			found = &list[i]
		}
	}
	if found == nil || found.Status != "ok" || found.Message != "connected PostgreSQL 16" || found.CheckedAt == nil || found.AdminUser != "" {
		t.Fatalf("status: %+v", found)
	}

	// A controller's check-in carries no list: the cluster component fetches it.
	controller := AgentReport{Cluster: cluster, Time: time.Now().Unix(), State: AgentRun}
	payload, _ := json.Marshal(controller)
	sum := sha256.Sum256(payload)
	sig, _ := ecdsa.SignASN1(rand.Reader, key, sum[:])
	if answer, err := enrollment.Control(ctx, issued.Certificate, string(payload), base64.StdEncoding.EncodeToString(sig)); err != nil || answer.Databases != nil {
		t.Fatalf("controller answer: %+v %v", answer.Databases, err)
	}

	// Edit: host and TLS change with no password, so the saved box stays.
	revision := ask(AgentReport{}).Databases.Revision
	edit := ManagedDatabaseInput{Cluster: cluster, Name: "orders-db", Engine: "postgres", Host: "db2.internal", Port: 5433, TLS: true, TLSVerify: true, TLSCA: testCAPEM(t),
		Mode: DatabaseModeExisting, Username: MonitorUser}
	if err := edit.ValidEdit(); err != nil {
		t.Fatal(err)
	}
	if err := edit.Valid(); !errors.Is(err, ErrInvalidDatabase) {
		t.Fatalf("an add still needs a password: %v", err)
	}
	edited, ok, err := store.UpdateManagedDatabase(ctx, saved.ID, edit, "admin")
	if err != nil || !ok || edited.Host != "db2.internal" || edited.Port != 5433 || !edited.TLS || !edited.TLSVerify || edited.TLSCA != edit.TLSCA || edited.Status != "waiting" || edited.Username != MonitorUser {
		t.Fatalf("edit: %+v %v %v", edited, ok, err)
	}
	after := ask(AgentReport{}).Databases
	if after.Revision == revision || after.Items[0].Host != "db2.internal" || !after.Items[0].TLS || !after.Items[0].TLSVerify || after.Items[0].TLSCA != edit.TLSCA {
		t.Fatalf("the agent did not get the edit: %+v", after)
	}
	if again, err := openBox(t, after.Items[0].Password, ecdhKey, SealAAD(cluster, item.ID, "password")); err != nil || again != monitor {
		t.Fatalf("the saved password changed: %v", err)
	}
	// Another user needs its password; another engine or workspace is refused.
	other := edit
	other.Username = "someone"
	if _, _, err := store.UpdateManagedDatabase(ctx, saved.ID, other, "admin"); !errors.Is(err, ErrInvalidDatabase) {
		t.Fatalf("new user without password: %v", err)
	}
	other.Password = "n3w"
	if edited, _, err := store.UpdateManagedDatabase(ctx, saved.ID, other, "admin"); err != nil || edited.Username != "someone" {
		t.Fatalf("new user with password: %+v %v", edited, err)
	}
	if got, err := openBox(t, ask(AgentReport{}).Databases.Items[0].Password, ecdhKey, SealAAD(cluster, item.ID, "password")); err != nil || got != "n3w" {
		t.Fatalf("new password: %q %v", got, err)
	}
	engine := edit
	engine.Engine, engine.Port = "mssql", 1433
	if _, _, err := store.UpdateManagedDatabase(ctx, saved.ID, engine, "admin"); !errors.Is(err, ErrInvalidDatabase) {
		t.Fatalf("engine change: %v", err)
	}
	if _, ok, err := store.UpdateManagedDatabase(ctx, 999999, edit, "admin"); ok || err != nil {
		t.Fatalf("missing entry: %v %v", ok, err)
	}

	if gone, err := store.DeleteManagedDatabase(ctx, saved.ID, "admin"); err != nil || !gone {
		t.Fatalf("delete: %v %v", gone, err)
	}
	if answer := ask(AgentReport{}); len(answer.Databases.Items) != 0 {
		t.Fatalf("after delete: %+v", answer.Databases)
	}
}
