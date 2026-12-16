package artemis

import (
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/pem"
	"errors"
	"math/big"
	"net"
	"net/url"
	"strings"
	"testing"
	"time"
)

type testAuthority struct {
	cert *x509.Certificate
	key  *ecdsa.PrivateKey
	pem  string
}

func testCA(t *testing.T, name string, parent *testAuthority, notAfter time.Time) *testAuthority {
	t.Helper()
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	template := &x509.Certificate{SerialNumber: big.NewInt(time.Now().UnixNano()), Subject: pkix.Name{CommonName: name},
		NotBefore: time.Now().Add(-time.Hour), NotAfter: notAfter, IsCA: true, BasicConstraintsValid: true,
		KeyUsage: x509.KeyUsageCertSign}
	signer, signerKey := template, key
	if parent != nil {
		signer, signerKey = parent.cert, parent.key
	}
	der, err := x509.CreateCertificate(rand.Reader, template, signer, &key.PublicKey, signerKey)
	if err != nil {
		t.Fatal(err)
	}
	cert, err := x509.ParseCertificate(der)
	if err != nil {
		t.Fatal(err)
	}
	return &testAuthority{cert: cert, key: key, pem: string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der}))}
}

func (a *testAuthority) keyPEM(t *testing.T) string {
	t.Helper()
	der, err := x509.MarshalPKCS8PrivateKey(a.key)
	if err != nil {
		t.Fatal(err)
	}
	return string(pem.EncodeToMemory(&pem.Block{Type: "PRIVATE KEY", Bytes: der}))
}

func testEnrollCA(t *testing.T) (*EnrollCA, *testAuthority) {
	t.Helper()
	far := time.Now().Add(10 * 365 * 24 * time.Hour)
	root := testCA(t, "root", nil, far)
	intermediate := testCA(t, "intermediate", root, far)
	ca, err := NewEnrollCA(intermediate.pem, intermediate.keyPEM(t), root.pem, root.pem)
	if err != nil {
		t.Fatal(err)
	}
	return ca, root
}

func testCSR(t *testing.T, key *ecdsa.PrivateKey, template *x509.CertificateRequest) *x509.CertificateRequest {
	t.Helper()
	der, err := x509.CreateCertificateRequest(rand.Reader, template, key)
	if err != nil {
		t.Fatal(err)
	}
	encoded := string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE REQUEST", Bytes: der}))
	csr, err := parseEnrollCSR(encoded)
	if err != nil {
		t.Fatal(err)
	}
	return csr
}

func newKey(t *testing.T) *ecdsa.PrivateKey {
	t.Helper()
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	return key
}

func TestSignedCertificateTakesOnlyTheKeyFromTheRequest(t *testing.T) {
	ca, root := testEnrollCA(t)
	spiffe, _ := url.Parse("spiffe://evil")
	csr := testCSR(t, newKey(t), &x509.CertificateRequest{
		Subject:        pkix.Name{CommonName: "unified-hub", Organization: []string{"Evil"}},
		DNSNames:       []string{"platform.example.com"},
		IPAddresses:    []net.IP{net.ParseIP("10.0.0.1")},
		EmailAddresses: []string{"a@b.c"},
		URIs:           []*url.URL{spiffe},
	})
	chain, issued, err := ca.sign(csr, "payments", enrollCertTTL)
	if err != nil {
		t.Fatal(err)
	}
	if issued.Subject.CommonName != "unified-agent-payments" || issued.Subject.Organization[0] != "Unified PoC" {
		t.Errorf("subject %v", issued.Subject)
	}
	if issued.IsCA || len(issued.DNSNames)+len(issued.IPAddresses)+len(issued.EmailAddresses)+len(issued.URIs) != 0 {
		t.Errorf("the request reached the certificate: %+v", issued)
	}
	if len(issued.ExtKeyUsage) != 1 || issued.ExtKeyUsage[0] != x509.ExtKeyUsageClientAuth {
		t.Errorf("usage %v", issued.ExtKeyUsage)
	}
	if got := issued.NotAfter.Sub(time.Now()); got > enrollCertTTL+time.Minute {
		t.Errorf("lifetime %v", got)
	}
	// The chain alone must reach the root: the edge holds nothing else.
	roots := x509.NewCertPool()
	roots.AddCert(root.cert)
	intermediates := x509.NewCertPool()
	for rest := []byte(chain); ; {
		var block *pem.Block
		if block, rest = pem.Decode(rest); block == nil {
			break
		}
		if cert, err := x509.ParseCertificate(block.Bytes); err == nil {
			intermediates.AddCert(cert)
		}
	}
	if _, err := issued.Verify(x509.VerifyOptions{Roots: roots, Intermediates: intermediates, KeyUsages: []x509.ExtKeyUsage{x509.ExtKeyUsageClientAuth}}); err != nil {
		t.Errorf("chain does not verify: %v", err)
	}
}

func TestSignedCertificateStopsAtTheSigningCA(t *testing.T) {
	ca, _ := testEnrollCA(t)
	_, year, err := ca.sign(testCSR(t, newKey(t), &x509.CertificateRequest{}), "payments", 365*24*time.Hour)
	if err != nil {
		t.Fatal(err)
	}
	if left := time.Until(year.NotAfter); left < 364*24*time.Hour || left > 366*24*time.Hour {
		t.Errorf("a 365 day certificate has %v", left)
	}
	_, capped, err := ca.sign(testCSR(t, newKey(t), &x509.CertificateRequest{}), "payments", 100*365*24*time.Hour)
	if err != nil {
		t.Fatal(err)
	}
	if !capped.NotAfter.Equal(ca.cert.NotAfter) {
		t.Errorf("not capped: %v, CA %v", capped.NotAfter, ca.cert.NotAfter)
	}
}

func TestRenewalNeedsTheCurrentKeyAndTheWindow(t *testing.T) {
	ca, _ := testEnrollCA(t)
	key := newKey(t)
	csr := testCSR(t, key, &x509.CertificateRequest{})
	chain, issued, err := ca.sign(csr, "payments", enrollCertTTL)
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := ca.verifyCurrent(chain, csr); !errors.Is(err, ErrEnrollRefused) {
		t.Errorf("a fresh certificate renewed: %v", err)
	}
	ca.now = func() time.Time { return issued.NotAfter.Add(-10 * 24 * time.Hour) }
	if cluster, _, err := ca.verifyCurrent(chain, csr); err != nil || cluster != "payments" {
		t.Errorf("due renewal: %q %v", cluster, err)
	}
	if _, _, err := ca.verifyCurrent(chain, testCSR(t, newKey(t), &x509.CertificateRequest{})); !errors.Is(err, ErrEnrollRefused) {
		t.Errorf("another key renewed: %v", err)
	}
	if _, _, err := ca.verifyCurrent("not a certificate", csr); !errors.Is(err, ErrEnrollRefused) {
		t.Errorf("garbage renewed: %v", err)
	}
	ca.now = func() time.Time { return issued.NotAfter.Add(time.Hour) }
	if _, _, err := ca.verifyCurrent(chain, csr); !errors.Is(err, ErrEnrollRefused) {
		t.Errorf("an expired certificate renewed: %v", err)
	}
}

func TestRenewalRefusesAnotherAuthorityAndOtherNames(t *testing.T) {
	ca, root := testEnrollCA(t)
	other, _ := testEnrollCA(t)
	key := newKey(t)
	csr := testCSR(t, key, &x509.CertificateRequest{})
	chain, issued, err := other.sign(csr, "payments", enrollCertTTL)
	if err != nil {
		t.Fatal(err)
	}
	ca.now = func() time.Time { return issued.NotAfter.Add(-time.Hour) }
	if _, _, err := ca.verifyCurrent(chain, csr); !errors.Is(err, ErrEnrollRefused) {
		t.Errorf("another CA's certificate renewed: %v", err)
	}
	// A certificate the root signed for something else, such as the edge.
	template := &x509.Certificate{SerialNumber: big.NewInt(9), Subject: pkix.Name{CommonName: "console-query"},
		NotBefore: time.Now().Add(-time.Hour), NotAfter: time.Now().Add(24 * time.Hour), ExtKeyUsage: []x509.ExtKeyUsage{x509.ExtKeyUsageClientAuth}}
	der, err := x509.CreateCertificate(rand.Reader, template, root.cert, &key.PublicKey, root.key)
	if err != nil {
		t.Fatal(err)
	}
	ca.now = time.Now
	if _, _, err := ca.verifyCurrent(string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der})), csr); !errors.Is(err, ErrEnrollRefused) {
		t.Errorf("a certificate of another service renewed: %v", err)
	}
}

func TestParseCSRRefusesBadInput(t *testing.T) {
	for name, input := range map[string]string{
		"empty":    "",
		"not pem":  "hello",
		"wrong":    string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: []byte("x")})),
		"garbage":  string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE REQUEST", Bytes: []byte("x")})),
		"too long": strings.Repeat("x", 17<<10),
	} {
		if _, err := parseEnrollCSR(input); !errors.Is(err, ErrEnrollRefused) {
			t.Errorf("%s: %v", name, err)
		}
	}
}

func TestEnrollCAIsUnavailableWithoutItsParts(t *testing.T) {
	if _, err := NewEnrollCA("", "", "", ""); !errors.Is(err, ErrEnrollUnavailable) {
		t.Errorf("empty: %v", err)
	}
	far := time.Now().Add(time.Hour)
	root, stranger := testCA(t, "root", nil, far), testCA(t, "stranger", nil, far)
	intermediate := testCA(t, "intermediate", root, far)
	if _, err := NewEnrollCA(intermediate.pem, intermediate.keyPEM(t), stranger.pem, stranger.pem); !errors.Is(err, ErrEnrollUnavailable) {
		t.Errorf("an intermediate of another root: %v", err)
	}
}

func TestEnrollClusterNames(t *testing.T) {
	for name, want := range map[string]bool{"payments": true, "tso-demo-shopv2-aks-dev": true, "a": true, "": false, "-a": false, "a-": false,
		"A": false, "a.b": false, "a/b": false, strings.Repeat("a", 64): false} {
		if enrollClusterPattern.MatchString(name) != want {
			t.Errorf("%q: want %v", name, want)
		}
	}
}
