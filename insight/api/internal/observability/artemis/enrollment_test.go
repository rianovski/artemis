package artemis

import (
	"bytes"
	"context"
	"crypto"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/mldsa"
	"crypto/rand"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/asn1"
	"encoding/base64"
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

func mldsaCSR(t *testing.T, key *mldsa.PrivateKey) string {
	t.Helper()
	der, err := x509.CreateCertificateRequest(rand.Reader, &x509.CertificateRequest{}, key)
	if err != nil {
		t.Fatal(err)
	}
	return string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE REQUEST", Bytes: der}))
}

func TestMLDSAEnrollsOnlyWhenAllowed(t *testing.T) {
	key65, _ := mldsa.GenerateKey(mldsa.MLDSA65())
	key44, _ := mldsa.GenerateKey(mldsa.MLDSA44())
	p384, _ := ecdsa.GenerateKey(elliptic.P384(), rand.Reader)
	off, on := NewEnrollment(nil, nil), NewEnrollment(nil, nil).WithMLDSA(true)
	if off.enrollable(key65.Public()) || !on.enrollable(key65.Public()) {
		t.Error("ML-DSA-65 must follow the switch")
	}
	for _, e := range []*Enrollment{off, on} {
		if !e.enrollable(newKey(t).Public()) {
			t.Error("P-256 refused")
		}
		if e.enrollable(key44.Public()) || e.enrollable(p384.Public()) || e.enrollable(nil) {
			t.Error("a kind of key no agent has was accepted")
		}
	}
	// Refused before anything is read or a token is spent (the store is nil).
	ca, _ := testEnrollCA(t)
	refuses := NewEnrollment(nil, func() (*EnrollCA, error) { return ca, nil })
	if _, err := refuses.Enroll(context.Background(), enrollTokenPrefix+"x", "payments", mldsaCSR(t, key65), ""); !errors.Is(err, ErrEnrollRefused) {
		t.Errorf("switched off: %v", err)
	}
}

func TestEnrollKeyReadsBothMLDSAForms(t *testing.T) {
	for last, params := range map[int]mldsa.Parameters{17: mldsa.MLDSA44(), 18: mldsa.MLDSA65(), 19: mldsa.MLDSA87()} {
		key, _ := mldsa.GenerateKey(params)
		seedOnly, err := x509.MarshalPKCS8PrivateKey(key)
		if err != nil {
			t.Fatal(err)
		}
		inner, _ := asn1.Marshal(struct{ Seed, Expanded []byte }{key.Bytes(), make([]byte, 2560)})
		openssl, _ := asn1.Marshal(struct {
			Version   int
			Algorithm pkix.AlgorithmIdentifier
			Key       []byte
		}{Algorithm: pkix.AlgorithmIdentifier{Algorithm: asn1.ObjectIdentifier{2, 16, 840, 1, 101, 3, 4, 3, last}}, Key: inner})
		for name, der := range map[string][]byte{"seed": seedOnly, "OpenSSL": openssl} {
			got, err := parseEnrollKey(&pem.Block{Bytes: der})
			if err != nil || !key.Equal(got) {
				t.Errorf("%v %s: %v", params, name, err)
			}
		}
	}
	if _, err := parseEnrollKey(&pem.Block{Bytes: []byte("x")}); err == nil {
		t.Error("read garbage")
	}
}

func TestMLDSACertificatesRenewAndSign(t *testing.T) {
	key, _ := mldsa.GenerateKey(mldsa.MLDSA65())
	other, _ := mldsa.GenerateKey(mldsa.MLDSA65())
	ca, _ := testEnrollCA(t)
	csr, err := parseEnrollCSR(mldsaCSR(t, key))
	if err != nil {
		t.Fatal(err)
	}
	chain, leaf, err := ca.sign(csr, "payments", 24*time.Hour)
	if err != nil {
		t.Fatal(err)
	}
	if cluster, _, err := ca.verifyCurrent(chain, csr); err != nil || cluster != "payments" {
		t.Errorf("renewal with the same key: %q %v", cluster, err)
	}
	strange, _ := parseEnrollCSR(mldsaCSR(t, other))
	if _, _, err := ca.verifyCurrent(chain, strange); !errors.Is(err, ErrEnrollRefused) {
		t.Errorf("renewal with another key: %v", err)
	}
	payload := []byte(`{"cluster":"payments"}`)
	signature, err := key.Sign(rand.Reader, payload, crypto.Hash(0))
	if err != nil {
		t.Fatal(err)
	}
	if !signedBy(leaf.PublicKey, payload, signature) || signedBy(leaf.PublicKey, []byte("{}"), signature) || signedBy(other.Public(), payload, signature) || signedBy(nil, payload, signature) {
		t.Error("signature check")
	}
	// Its database passwords are sealed to the point it announces.
	seal := newKey(t)
	point, _ := seal.ECDH()
	announced := base64.StdEncoding.EncodeToString(point.PublicKey().Bytes())
	if got, err := agentPoint(chain, announced); err != nil || !bytes.Equal(got, point.PublicKey().Bytes()) {
		t.Errorf("announced point: %v", err)
	}
	for _, bad := range []string{"", "!", "BAEC"} {
		if _, err := agentPoint(chain, bad); err == nil {
			t.Errorf("accepted %q as a point", bad)
		}
	}
	// A P-256 certificate's own key counts, whatever is announced.
	own := newKey(t)
	classical, _, _ := ca.sign(testCSR(t, own, &x509.CertificateRequest{}), "payments", 24*time.Hour)
	ownPoint, _ := own.ECDH()
	if got, err := agentPoint(classical, announced); err != nil || !bytes.Equal(got, ownPoint.PublicKey().Bytes()) {
		t.Errorf("certificate's point: %v", err)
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
