package artemis

import (
	"context"
	"crypto/rand"
	"crypto/x509"
	"encoding/pem"
	"errors"
	"testing"
	"time"

	"artemis-insight/internal/observability/pgtesting"
)

func TestEnrollmentTokenLifecycle(t *testing.T) {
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
	csrPEM := func() string {
		der, err := x509.CreateCertificateRequest(rand.Reader, &x509.CertificateRequest{}, newKey(t))
		if err != nil {
			t.Fatal(err)
		}
		return string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE REQUEST", Bytes: der}))
	}

	if _, _, err := store.CreateEnrollToken(ctx, "Not Valid", "admin", 90); !errors.Is(err, ErrInvalidEnrollCluster) {
		t.Fatalf("invalid name: %v", err)
	}
	if _, _, err := store.CreateEnrollToken(ctx, "payments", "admin", 7); !errors.Is(err, ErrInvalidEnrollValidity) {
		t.Fatalf("invalid validity: %v", err)
	}
	token, created, err := store.CreateEnrollToken(ctx, "payments", "admin", 90)
	if err != nil {
		t.Fatal(err)
	}
	var stored int
	if err := db.QueryRowContext(ctx, `SELECT COUNT(*) FROM observability.observability_enroll_tokens WHERE token_hash = $1`, token).Scan(&stored); err != nil || stored != 0 {
		t.Fatalf("the token itself is stored: %d %v", stored, err)
	}

	first := csrPEM()
	if _, err := enrollment.Enroll(ctx, token, "other-cluster", first, "test"); !errors.Is(err, ErrEnrollRefused) {
		t.Errorf("another cluster: %v", err)
	}
	if _, err := enrollment.Enroll(ctx, "aet_wrong", "payments", first, "test"); !errors.Is(err, ErrEnrollRefused) {
		t.Errorf("wrong token: %v", err)
	}
	issued, err := enrollment.Enroll(ctx, token, "payments", first, "test")
	if err != nil || issued.Certificate == "" {
		t.Fatalf("enroll: %v", err)
	}
	if _, err := enrollment.Enroll(ctx, token, "payments", first, "test"); err != nil {
		t.Errorf("a retry with the same key: %v", err)
	}
	if _, err := enrollment.Enroll(ctx, token, "payments", csrPEM(), "test"); !errors.Is(err, ErrEnrollRefused) {
		t.Errorf("a second key on a used token: %v", err)
	}

	expired, expiredRow, err := store.CreateEnrollToken(ctx, "payments", "admin", 90)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := db.ExecContext(ctx, `UPDATE observability.observability_enroll_tokens SET expires_at = NOW() - INTERVAL '1 minute' WHERE id = $1`, expiredRow.ID); err != nil {
		t.Fatal(err)
	}
	if _, err := enrollment.Enroll(ctx, expired, "payments", csrPEM(), "test"); !errors.Is(err, ErrEnrollRefused) {
		t.Errorf("an expired token: %v", err)
	}

	revoked, revokedRow, err := store.CreateEnrollToken(ctx, "payments", "admin", 90)
	if err != nil {
		t.Fatal(err)
	}
	if err := store.RevokeEnrollToken(ctx, revokedRow.ID, "admin"); err != nil {
		t.Fatal(err)
	}
	if _, err := enrollment.Enroll(ctx, revoked, "payments", csrPEM(), "test"); !errors.Is(err, ErrEnrollRefused) {
		t.Errorf("a revoked token: %v", err)
	}

	tokens, err := store.EnrollTokens(ctx)
	if err != nil {
		t.Fatal(err)
	}
	var seen bool
	for _, row := range tokens {
		if row.ID == created.ID {
			seen = row.UsedAt != nil && row.CertNotAfter != nil
		}
	}
	if !seen {
		t.Errorf("the used token does not show its certificate: %+v", tokens)
	}
	if blocked, _, err := store.enrollmentState(ctx, "payments"); err != nil || blocked {
		t.Errorf("an installed cluster reads as revoked: %v %v", blocked, err)
	}
	if err := store.RevokeEnrollToken(ctx, created.ID, "admin"); err != nil {
		t.Fatal(err)
	}
	if blocked, _, err := store.enrollmentState(ctx, "payments"); err != nil || !blocked {
		t.Errorf("a revoked installation can still renew: %v %v", blocked, err)
	}
	key := newKey(t)
	csr := testCSR(t, key, &x509.CertificateRequest{})
	chain, cert, err := ca.sign(csr, "payments", enrollCertTTL)
	if err != nil {
		t.Fatal(err)
	}
	ca.now = func() time.Time { return cert.NotAfter.Add(-time.Hour) }
	csrDER, err := x509.CreateCertificateRequest(rand.Reader, &x509.CertificateRequest{}, key)
	if err != nil {
		t.Fatal(err)
	}
	renewCSR := string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE REQUEST", Bytes: csrDER}))
	if _, err := enrollment.Renew(ctx, chain, renewCSR, "test"); !errors.Is(err, ErrEnrollRefused) {
		t.Errorf("renew after revoke: %v", err)
	}
	ca.now = time.Now
	again, _, err := store.CreateEnrollToken(ctx, "payments", "admin", 90)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := enrollment.Enroll(ctx, again, "payments", csrPEM(), "test"); err != nil {
		t.Fatal(err)
	}
	ca.now = func() time.Time { return cert.NotAfter.Add(-time.Hour) }
	if _, err := enrollment.Renew(ctx, chain, renewCSR, "test"); err != nil {
		t.Errorf("renew after installing again: %v", err)
	}
	ca.now = time.Now
	yearToken, _, err := store.CreateEnrollToken(ctx, "yearly", "admin", 365)
	if err != nil {
		t.Fatal(err)
	}
	yearKey := newKey(t)
	yearDER, err := x509.CreateCertificateRequest(rand.Reader, &x509.CertificateRequest{}, yearKey)
	if err != nil {
		t.Fatal(err)
	}
	yearCSR := string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE REQUEST", Bytes: yearDER}))
	yearIssued, err := enrollment.Enroll(ctx, yearToken, "yearly", yearCSR, "test")
	if err != nil {
		t.Fatal(err)
	}
	notAfter := func(chain string) time.Time {
		t.Helper()
		block, _ := pem.Decode([]byte(chain))
		parsed, err := x509.ParseCertificate(block.Bytes)
		if err != nil {
			t.Fatal(err)
		}
		return parsed.NotAfter
	}
	first365 := notAfter(yearIssued.Certificate)
	if left := time.Until(first365); left < 364*24*time.Hour {
		t.Errorf("enrolled with %v left, asked for 365 days", left)
	}
	renewAt := first365.Add(-10 * 24 * time.Hour)
	ca.now = func() time.Time { return renewAt }
	renewed, err := enrollment.Renew(ctx, yearIssued.Certificate, yearCSR, "test")
	if err != nil {
		t.Fatal(err)
	}
	if got := notAfter(renewed.Certificate).Sub(renewAt); got < 364*24*time.Hour {
		t.Errorf("renewed for %v, the token asked for 365 days", got)
	}
	ca.now = time.Now
	var audits int
	if err := db.QueryRowContext(ctx, `SELECT COUNT(*) FROM observability.audit_events WHERE domain = 'artemis-enrollment' AND action = 'enrolled'`).Scan(&audits); err != nil || audits < 2 {
		t.Errorf("audit rows: %d %v", audits, err)
	}
}
