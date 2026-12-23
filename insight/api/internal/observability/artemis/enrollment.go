package artemis

import (
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/mldsa"
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"crypto/x509"
	"crypto/x509/pkix"
	"database/sql"
	"encoding/asn1"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"encoding/pem"
	"errors"
	"fmt"
	"math/big"
	"regexp"
	"slices"
	"strings"
	"time"
)

// An agent install enrolls itself: an administrator mints a token for a cluster,
// the chart's Job sends it with a CSR, and core-api answers with a client
// certificate signed by an intermediate CA. The key never leaves the cluster.
// Renewal needs no token: the agent proves itself with its current certificate
// and a CSR signed by the same key.
const (
	enrollTokenPrefix = "aet_"
	enrollTokenTTL    = 24 * time.Hour
	enrollCertTTL     = 90 * 24 * time.Hour
	enrollDefaultDays = 90
	// A certificate with more left than this is refused a renewal, so a stolen
	// one cannot be kept alive early and repeatedly without showing in the audit.
	enrollRenewWindow = 60 * 24 * time.Hour
	enrollCommonName  = "unified-agent-"
)

var (
	// ErrEnrollRefused is every refusal. The caller is not told which check failed.
	ErrEnrollRefused = errors.New("artemis: enrollment refused")
	// ErrEnrollUnavailable means this server holds no usable signing CA.
	ErrEnrollUnavailable = errors.New("artemis: enrollment is not configured")
	// ErrInvalidEnrollCluster is a cluster name the chart would not accept.
	ErrInvalidEnrollCluster = errors.New("artemis: invalid cluster name")
	// ErrInvalidEnrollKind is a token kind other than cluster or hosts.
	ErrInvalidEnrollKind = errors.New("artemis: invalid token kind")
	// ErrInvalidEnrollValidity is a certificate lifetime not on the list.
	ErrInvalidEnrollValidity = errors.New("artemis: invalid certificate validity")
)

// EnrollValidityDays are the certificate lifetimes an administrator may choose.
// Nothing shorter than 90: the agent renews with 30 days left, so a shorter
// certificate would renew every day.
var EnrollValidityDays = []int{90, 180, 365}

var enrollClusterPattern = regexp.MustCompile(`^[a-z0-9]([-a-z0-9]{0,61}[a-z0-9])?$`)

// EnrollToken is a token as administrators see it. The secret is shown once, at creation.
type EnrollToken struct {
	ID           int64      `json:"id"`
	Cluster      string     `json:"cluster"`
	CreatedBy    string     `json:"created_by"`
	CreatedAt    time.Time  `json:"created_at"`
	ExpiresAt    time.Time  `json:"expires_at"`
	UsedAt       *time.Time `json:"used_at"`
	RevokedAt    *time.Time `json:"revoked_at"`
	CertNotAfter *time.Time `json:"cert_not_after"`
	ValidityDays int        `json:"validity_days"`
	// Kind is "cluster" (one install) or "hosts" (every host of a group
	// installed before the token expires).
	Kind string `json:"kind"`
}

// EnrollIssued is what an enrolling agent stores.
type EnrollIssued struct {
	Certificate string `json:"certificate"`
	TrustBundle string `json:"trust_bundle"`
}

// EnrollCA signs agent certificates.
type EnrollCA struct {
	cert        *x509.Certificate
	key         any
	chain       string
	roots       *x509.CertPool
	trustBundle string
	now         func() time.Time
}

// NewEnrollCA takes PEM: the intermediate certificate and key, the root that
// signed it (and today's certificates), and the bundle agents verify the hub with.
func NewEnrollCA(certPEM, keyPEM, rootPEM, bundlePEM string) (*EnrollCA, error) {
	if strings.TrimSpace(certPEM) == "" || strings.TrimSpace(keyPEM) == "" || strings.TrimSpace(rootPEM) == "" || strings.TrimSpace(bundlePEM) == "" {
		return nil, ErrEnrollUnavailable
	}
	block, _ := pem.Decode([]byte(certPEM))
	if block == nil {
		return nil, fmt.Errorf("%w: the CA certificate is not PEM", ErrEnrollUnavailable)
	}
	cert, err := x509.ParseCertificate(block.Bytes)
	if err != nil {
		return nil, fmt.Errorf("%w: %v", ErrEnrollUnavailable, err)
	}
	if !cert.IsCA {
		return nil, fmt.Errorf("%w: the signing certificate is not a CA", ErrEnrollUnavailable)
	}
	keyBlock, _ := pem.Decode([]byte(keyPEM))
	if keyBlock == nil {
		return nil, fmt.Errorf("%w: the CA key is not PEM", ErrEnrollUnavailable)
	}
	key, err := parseEnrollKey(keyBlock)
	if err != nil {
		return nil, fmt.Errorf("%w: %v", ErrEnrollUnavailable, err)
	}
	roots := x509.NewCertPool()
	if !roots.AppendCertsFromPEM([]byte(rootPEM)) {
		return nil, fmt.Errorf("%w: the root certificate is not PEM", ErrEnrollUnavailable)
	}
	intermediates := x509.NewCertPool()
	intermediates.AddCert(cert)
	if _, err := cert.Verify(x509.VerifyOptions{Roots: roots, Intermediates: intermediates, KeyUsages: []x509.ExtKeyUsage{x509.ExtKeyUsageAny}}); err != nil {
		return nil, fmt.Errorf("%w: the CA does not chain to the root: %v", ErrEnrollUnavailable, err)
	}
	return &EnrollCA{cert: cert, key: key, chain: certPEM, roots: roots, trustBundle: bundlePEM, now: time.Now}, nil
}

func parseEnrollKey(block *pem.Block) (any, error) {
	if key, err := x509.ParsePKCS8PrivateKey(block.Bytes); err == nil {
		return key, nil
	}
	if key, err := x509.ParseECPrivateKey(block.Bytes); err == nil {
		return key, nil
	}
	if key, err := parseSeedAndKey(block.Bytes); err == nil {
		return key, nil
	}
	return x509.ParsePKCS1PrivateKey(block.Bytes)
}

// parseSeedAndKey reads an ML-DSA key as OpenSSL writes it unless told
// otherwise: the seed and the expanded key together (RFC 9881's "both"). The
// standard library reads only the seed alone, from which the key follows.
func parseSeedAndKey(der []byte) (*mldsa.PrivateKey, error) {
	var pkcs8 struct {
		Version   int
		Algorithm pkix.AlgorithmIdentifier
		Key       []byte
	}
	if rest, err := asn1.Unmarshal(der, &pkcs8); err != nil || len(rest) > 0 {
		return nil, errors.New("not PKCS #8")
	}
	var both struct{ Seed, Expanded []byte }
	if rest, err := asn1.Unmarshal(pkcs8.Key, &both); err != nil || len(rest) > 0 {
		return nil, errors.New("not a seed and a key")
	}
	// id-ml-dsa-44, -65 and -87.
	arc := asn1.ObjectIdentifier{2, 16, 840, 1, 101, 3, 4, 3}
	for last, params := range map[int]mldsa.Parameters{17: mldsa.MLDSA44(), 18: mldsa.MLDSA65(), 19: mldsa.MLDSA87()} {
		if pkcs8.Algorithm.Algorithm.Equal(append(arc[:len(arc):len(arc)], last)) {
			return mldsa.NewPrivateKey(params, both.Seed)
		}
	}
	return nil, errors.New("not an ML-DSA key")
}

func parseEnrollCSR(csrPEM string) (*x509.CertificateRequest, error) {
	if len(csrPEM) > 16<<10 {
		return nil, ErrEnrollRefused
	}
	block, _ := pem.Decode([]byte(csrPEM))
	if block == nil || block.Type != "CERTIFICATE REQUEST" {
		return nil, ErrEnrollRefused
	}
	csr, err := x509.ParseCertificateRequest(block.Bytes)
	if err != nil || csr.CheckSignature() != nil {
		return nil, ErrEnrollRefused
	}
	return csr, nil
}

// sign issues a client certificate. Nothing but the public key comes from the
// CSR: a requested name, usage or extension has no effect on what is signed.
func (ca *EnrollCA) sign(csr *x509.CertificateRequest, cluster string, ttl time.Duration) (string, *x509.Certificate, error) {
	serial, err := rand.Int(rand.Reader, new(big.Int).Lsh(big.NewInt(1), 128))
	if err != nil {
		return "", nil, err
	}
	now := ca.now()
	notAfter := now.Add(ttl)
	if notAfter.After(ca.cert.NotAfter) {
		notAfter = ca.cert.NotAfter
	}
	template := &x509.Certificate{
		SerialNumber:          serial,
		Subject:               pkix.Name{Organization: []string{"Unified PoC"}, CommonName: enrollCommonName + cluster},
		NotBefore:             now.Add(-5 * time.Minute),
		NotAfter:              notAfter,
		KeyUsage:              x509.KeyUsageDigitalSignature,
		ExtKeyUsage:           []x509.ExtKeyUsage{x509.ExtKeyUsageClientAuth},
		BasicConstraintsValid: true,
	}
	der, err := x509.CreateCertificate(rand.Reader, template, ca.cert, csr.PublicKey, ca.key)
	if err != nil {
		return "", nil, err
	}
	issued, err := x509.ParseCertificate(der)
	if err != nil {
		return "", nil, err
	}
	// The leaf and the intermediate: the edge only holds the root.
	chain := string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der})) + strings.TrimSpace(ca.chain) + "\n"
	return chain, issued, nil
}

// verifyAgent returns an unexpired agent certificate and the cluster it
// belongs to, when the chain leads to a root this server trusts.
func (ca *EnrollCA) verifyAgent(certPEM string) (*x509.Certificate, string, error) {
	rest := []byte(certPEM)
	var leaf *x509.Certificate
	intermediates := x509.NewCertPool()
	for {
		var block *pem.Block
		block, rest = pem.Decode(rest)
		if block == nil {
			break
		}
		cert, err := x509.ParseCertificate(block.Bytes)
		if err != nil {
			return nil, "", ErrEnrollRefused
		}
		if leaf == nil {
			leaf = cert
		} else {
			intermediates.AddCert(cert)
		}
	}
	if leaf == nil {
		return nil, "", ErrEnrollRefused
	}
	if _, err := leaf.Verify(x509.VerifyOptions{Roots: ca.roots, Intermediates: intermediates, CurrentTime: ca.now(),
		KeyUsages: []x509.ExtKeyUsage{x509.ExtKeyUsageClientAuth}}); err != nil {
		return nil, "", ErrEnrollRefused
	}
	cluster, ok := strings.CutPrefix(leaf.Subject.CommonName, enrollCommonName)
	if !ok || !enrollClusterPattern.MatchString(cluster) {
		return nil, "", ErrEnrollRefused
	}
	return leaf, cluster, nil
}

// verifyCurrent returns the cluster an unexpired agent certificate belongs to,
// when csr is signed by that certificate's own key.
func (ca *EnrollCA) verifyCurrent(certPEM string, csr *x509.CertificateRequest) (string, string, error) {
	leaf, cluster, err := ca.verifyAgent(certPEM)
	if err != nil {
		return "", "", err
	}
	if leaf.NotAfter.Sub(ca.now()) > enrollRenewWindow {
		return "", "", ErrEnrollRefused
	}
	current, err := x509.MarshalPKIXPublicKey(leaf.PublicKey)
	if err != nil {
		return "", "", ErrEnrollRefused
	}
	requested, err := x509.MarshalPKIXPublicKey(csr.PublicKey)
	if err != nil || subtle.ConstantTimeCompare(current, requested) != 1 {
		return "", "", ErrEnrollRefused
	}
	return cluster, certSerial(leaf), nil
}

// certSerial is a certificate's serial as nginx's $ssl_client_serial writes it.
func certSerial(cert *x509.Certificate) string {
	return fmt.Sprintf("%X", cert.SerialNumber.Bytes())
}

// Enrollment answers enrolling and renewing agents, and their controllers.
type Enrollment struct {
	store    *SQLAdapter
	ca       func() (*EnrollCA, error)
	releases AgentReleases
	runtimes ApmRuntimes
	// Host packages (phase 18).
	hostReleases HostReleases
	// hostPackageLink replaces the registry's own address (host_package_link.go).
	hostPackageLink func(version, osName string) string
	labels          NamespaceProjectLabels
	// mldsa lets agents enroll with an ML-DSA-65 key (WithMLDSA).
	mldsa bool
}

// WithMLDSA lets agents enroll for post-quantum ML-DSA-65 certificates (agent
// 0.23 with ARTEMIS_IDENTITY=ml-dsa-65). Off unless asked for: the hub's edge
// has to verify them, or an agent that enrolled could send nothing. Agents that
// have such a certificate renew it either way.
func (e *Enrollment) WithMLDSA(on bool) *Enrollment {
	e.mldsa = on
	return e
}

// enrollable tells whether a certificate is issued for a key: P-256, or
// ML-DSA-65 when it is allowed.
func (e *Enrollment) enrollable(key any) bool {
	switch key := key.(type) {
	case *ecdsa.PublicKey:
		return key.Curve == elliptic.P256()
	case *mldsa.PublicKey:
		return e.mldsa && key.Parameters() == mldsa.MLDSA65()
	}
	return false
}

// signedBy checks an agent's signature on a payload: ECDSA over its SHA-256, or
// pure ML-DSA.
func signedBy(key any, payload, signature []byte) bool {
	switch key := key.(type) {
	case *ecdsa.PublicKey:
		sum := sha256.Sum256(payload)
		return ecdsa.VerifyASN1(key, sum[:], signature)
	case *mldsa.PublicKey:
		return mldsa.Verify(key, payload, signature, nil) == nil
	}
	return false
}

// WithRuntimes reads the language runtimes the agents detected, for APM.
func (e *Enrollment) WithRuntimes(runtimes ApmRuntimes) *Enrollment {
	e.runtimes = runtimes
	return e
}

// WithReleases names the newest agent build, for clusters that update.
func (e *Enrollment) WithReleases(releases AgentReleases) *Enrollment {
	e.releases = releases
	return e
}

// NewEnrollment reads the CA through ca on each request, so a CA added to the
// secret store later needs no restart.
func NewEnrollment(store *SQLAdapter, ca func() (*EnrollCA, error)) *Enrollment {
	return &Enrollment{store: store, ca: ca}
}

// Enroll spends a token. Sending the same CSR again answers again, so a Job
// whose response was lost does not burn the token.
func (e *Enrollment) Enroll(ctx context.Context, token, cluster, csrPEM, from string) (EnrollIssued, error) {
	return e.EnrollAs(ctx, token, cluster, "", csrPEM, from)
}

// EnrollAs is Enroll for one host of a group (host is its name; "" for a
// cluster). A hosts token serves every host until it expires.
func (e *Enrollment) EnrollAs(ctx context.Context, token, cluster, host, csrPEM, from string) (EnrollIssued, error) {
	host = strings.ToLower(strings.TrimSpace(host))
	if host != "" && !hostNamePattern.MatchString(host) {
		return EnrollIssued{}, ErrEnrollRefused
	}
	ca, err := e.ca()
	if err != nil {
		return EnrollIssued{}, err
	}
	if !enrollClusterPattern.MatchString(cluster) || !strings.HasPrefix(token, enrollTokenPrefix) {
		return EnrollIssued{}, ErrEnrollRefused
	}
	csr, err := parseEnrollCSR(csrPEM)
	if err != nil {
		return EnrollIssued{}, err
	}
	// Before the token is claimed, so a refused key does not spend it.
	if !e.enrollable(csr.PublicKey) {
		return EnrollIssued{}, ErrEnrollRefused
	}
	sum := sha256.Sum256(csr.RawSubjectPublicKeyInfo)
	id, days, kind, err := e.store.claimEnrollToken(ctx, token, cluster, hex.EncodeToString(sum[:]))
	if err != nil {
		return EnrollIssued{}, err
	}
	if kind != EnrollKindHosts {
		host = ""
	}
	chain, issued, err := ca.sign(csr, cluster, time.Duration(days)*24*time.Hour)
	if err != nil {
		return EnrollIssued{}, err
	}
	if err := e.store.recordEnrollment(ctx, id, cluster, "enrolled", from, issued, kind, host); err != nil {
		return EnrollIssued{}, err
	}
	return EnrollIssued{Certificate: chain, TrustBundle: ca.trustBundle}, nil
}

// Renew replaces a current certificate.
func (e *Enrollment) Renew(ctx context.Context, certPEM, csrPEM, from string) (EnrollIssued, error) {
	ca, err := e.ca()
	if err != nil {
		return EnrollIssued{}, err
	}
	csr, err := parseEnrollCSR(csrPEM)
	if err != nil {
		return EnrollIssued{}, err
	}
	cluster, serial, err := ca.verifyCurrent(certPEM, csr)
	if err != nil {
		return EnrollIssued{}, err
	}
	revoked, days, err := e.store.enrollmentState(ctx, cluster)
	if err != nil {
		return EnrollIssued{}, err
	}
	certRevoked, err := e.store.serialRevoked(ctx, serial)
	if err != nil {
		return EnrollIssued{}, err
	}
	if revoked || certRevoked {
		return EnrollIssued{}, ErrEnrollRefused
	}
	chain, issued, err := ca.sign(csr, cluster, time.Duration(days)*24*time.Hour)
	if err != nil {
		return EnrollIssued{}, err
	}
	if err := e.store.recordEnrollment(ctx, 0, cluster, "renewed", from, issued, "", ""); err != nil {
		return EnrollIssued{}, err
	}
	return EnrollIssued{Certificate: chain, TrustBundle: ca.trustBundle}, nil
}

func enrollTokenHash(token string) string {
	sum := sha256.Sum256([]byte(token))
	return hex.EncodeToString(sum[:])
}

// CreateEnrollToken mints a token for a cluster. Only its hash is stored.
func (a *SQLAdapter) CreateEnrollToken(ctx context.Context, cluster, by string, validityDays int) (string, EnrollToken, error) {
	return a.CreateEnrollTokenKind(ctx, cluster, by, validityDays, EnrollKindCluster)
}

// CreateEnrollTokenKind mints a cluster token or a hosts token (phase 18).
func (a *SQLAdapter) CreateEnrollTokenKind(ctx context.Context, cluster, by string, validityDays int, kind string) (string, EnrollToken, error) {
	if kind == "" {
		kind = EnrollKindCluster
	}
	if kind != EnrollKindCluster && kind != EnrollKindHosts {
		return "", EnrollToken{}, ErrInvalidEnrollKind
	}
	ttl := enrollTokenTTL
	if kind == EnrollKindHosts {
		ttl = enrollHostsTokenTTL
	}
	cluster = strings.TrimSpace(cluster)
	if !enrollClusterPattern.MatchString(cluster) {
		return "", EnrollToken{}, ErrInvalidEnrollCluster
	}
	if !slices.Contains(EnrollValidityDays, validityDays) {
		return "", EnrollToken{}, ErrInvalidEnrollValidity
	}
	a.ensureSchema(ctx)
	random := make([]byte, 32)
	if _, err := rand.Read(random); err != nil {
		return "", EnrollToken{}, err
	}
	token := enrollTokenPrefix + base64.RawURLEncoding.EncodeToString(random)
	created := EnrollToken{Cluster: cluster, CreatedBy: by, ValidityDays: validityDays, Kind: kind}
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return "", EnrollToken{}, err
	}
	defer tx.Rollback()
	if err := tx.QueryRowContext(ctx, `
		INSERT INTO observability.observability_enroll_tokens (token_hash, cluster, created_by, expires_at, validity_days, kind)
		VALUES ($1, $2, $3, NOW() + $4 * INTERVAL '1 second', $5, $6)
		RETURNING id, created_at, expires_at`, enrollTokenHash(token), cluster, by, int(ttl.Seconds()), validityDays, kind).
		Scan(&created.ID, &created.CreatedAt, &created.ExpiresAt); err != nil {
		return "", EnrollToken{}, err
	}
	if err := enrollAudit(ctx, tx, cluster, "token-created", by, map[string]any{"token_id": created.ID, "validity_days": validityDays, "kind": kind}); err != nil {
		return "", EnrollToken{}, err
	}
	if err := tx.Commit(); err != nil {
		return "", EnrollToken{}, err
	}
	return token, created, nil
}

// EnrollTokens lists the newest tokens.
func (a *SQLAdapter) EnrollTokens(ctx context.Context) ([]EnrollToken, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `
		SELECT id, cluster, created_by, created_at, expires_at, used_at, revoked_at, cert_not_after, validity_days, kind
		FROM observability.observability_enroll_tokens ORDER BY created_at DESC LIMIT 50`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	tokens := []EnrollToken{}
	for rows.Next() {
		var t EnrollToken
		if err := rows.Scan(&t.ID, &t.Cluster, &t.CreatedBy, &t.CreatedAt, &t.ExpiresAt, &t.UsedAt, &t.RevokedAt, &t.CertNotAfter, &t.ValidityDays, &t.Kind); err != nil {
			return nil, err
		}
		tokens = append(tokens, t)
	}
	return tokens, rows.Err()
}

// enrollmentState reads the token the cluster last enrolled with: whether it
// was revoked, and the lifetime its certificates get. Installing again with a
// new token replaces both.
func (a *SQLAdapter) enrollmentState(ctx context.Context, cluster string) (bool, int, error) {
	a.ensureSchema(ctx)
	var revoked bool
	var days int
	err := a.db.QueryRowContext(ctx, `
		SELECT revoked_at IS NOT NULL, validity_days FROM observability.observability_enroll_tokens
		WHERE cluster = $1 AND used_at IS NOT NULL ORDER BY used_at DESC LIMIT 1`, cluster).Scan(&revoked, &days)
	if errors.Is(err, sql.ErrNoRows) {
		return false, enrollDefaultDays, nil
	}
	return revoked, days, err
}

// RevokeEnrollToken stops a token. On a used one it removes the cluster: its
// agents uninstall themselves, its certificates are refused at the edge and
// can no longer renew.
func (a *SQLAdapter) RevokeEnrollToken(ctx context.Context, id int64, by string) error {
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	var cluster string
	err = tx.QueryRowContext(ctx, `
		UPDATE observability.observability_enroll_tokens SET revoked_at = NOW()
		WHERE id = $1 AND revoked_at IS NULL RETURNING cluster`, id).Scan(&cluster)
	if errors.Is(err, sql.ErrNoRows) {
		return nil
	}
	if err != nil {
		return err
	}
	if err := enrollAudit(ctx, tx, cluster, "token-revoked", by, map[string]any{"token_id": id}); err != nil {
		return err
	}
	var used bool
	if err := tx.QueryRowContext(ctx, `SELECT used_at IS NOT NULL FROM observability.observability_enroll_tokens WHERE id = $1`, id).Scan(&used); err != nil {
		return err
	}
	if used {
		if err := removeAgentCluster(ctx, tx, cluster, by); err != nil {
			return err
		}
	}
	return tx.Commit()
}

// HostsTokenLive reports whether token is a hosts token that can still
// enroll (not revoked, not expired). The host package download asks it; it
// marks nothing used.
func (e *Enrollment) HostsTokenLive(ctx context.Context, token string) (bool, error) {
	token = strings.TrimSpace(token)
	if token == "" {
		return false, nil
	}
	return e.store.hostsTokenLive(ctx, token)
}

func (a *SQLAdapter) hostsTokenLive(ctx context.Context, token string) (bool, error) {
	a.ensureSchema(ctx)
	var live bool
	err := a.db.QueryRowContext(ctx, `
		SELECT EXISTS (SELECT 1 FROM observability.observability_enroll_tokens
		WHERE token_hash = $1 AND kind = 'hosts' AND revoked_at IS NULL AND expires_at > NOW())`,
		enrollTokenHash(token)).Scan(&live)
	return live, err
}

// claimEnrollToken marks a token used by this key, atomically. A used cluster
// token answers only the key that used it, until the token's own expiry; a
// hosts token answers every key until then (each host has its own).
func (a *SQLAdapter) claimEnrollToken(ctx context.Context, token, cluster, keyHash string) (int64, int, string, error) {
	a.ensureSchema(ctx)
	var id int64
	var days int
	var kind string
	err := a.db.QueryRowContext(ctx, `
		UPDATE observability.observability_enroll_tokens
		SET used_at = COALESCE(used_at, NOW()), key_hash = $3
		WHERE token_hash = $1 AND cluster = $2 AND revoked_at IS NULL AND expires_at > NOW()
		  AND (used_at IS NULL OR key_hash = $3 OR kind = 'hosts')
		RETURNING id, validity_days, kind`, enrollTokenHash(token), cluster, keyHash).Scan(&id, &days, &kind)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, 0, "", ErrEnrollRefused
	}
	return id, days, kind, err
}

func (a *SQLAdapter) recordEnrollment(ctx context.Context, tokenID int64, cluster, action, from string, cert *x509.Certificate, kind, host string) error {
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if tokenID != 0 {
		if _, err := tx.ExecContext(ctx, `UPDATE observability.observability_enroll_tokens SET cert_not_after = $2 WHERE id = $1`, tokenID, cert.NotAfter); err != nil {
			return err
		}
	}
	if _, err := tx.ExecContext(ctx, `
		INSERT INTO observability.observability_agent_certs (serial, cluster, not_after) VALUES ($1, $2, $3)
		ON CONFLICT (serial) DO NOTHING`, certSerial(cert), cluster, cert.NotAfter); err != nil {
		return err
	}
	// A new install of a removed cluster runs again.
	if action == "enrolled" {
		if _, err := tx.ExecContext(ctx, `
			INSERT INTO observability.observability_agent_clusters (cluster, desired_state, changed_by, changed_at) VALUES ($1, 'run', 'enrollment', NOW())
			ON CONFLICT (cluster) DO UPDATE SET desired_state = 'run', auto_update = TRUE, update_to = '', changed_by = 'enrollment', changed_at = NOW()
			WHERE observability.observability_agent_clusters.desired_state = 'removed'`, cluster); err != nil {
			return err
		}
	}
	if kind == EnrollKindHosts {
		if err := recordHostEnrollment(ctx, tx, cluster, host); err != nil {
			return err
		}
	}
	details := map[string]any{
		"token_id": tokenID, "serial": cert.SerialNumber.Text(16), "not_after": cert.NotAfter.UTC().Format(time.RFC3339), "from": from,
	}
	if host != "" {
		details["host"] = host
	}
	if err := enrollAudit(ctx, tx, cluster, action, "agent", details); err != nil {
		return err
	}
	return tx.Commit()
}

func enrollAudit(ctx context.Context, tx *sql.Tx, cluster, action, actor string, details map[string]any) error {
	encoded, err := json.Marshal(details)
	if err != nil {
		return err
	}
	_, err = tx.ExecContext(ctx, `INSERT INTO observability.audit_events (domain, entity_id, action, actor, details)
		VALUES ('artemis-enrollment', $1, $2, $3, $4)`, cluster, action, actor, string(encoded))
	return err
}
