package artemis

import (
	"crypto/aes"
	"crypto/cipher"
	"crypto/ecdh"
	"crypto/ecdsa"
	"crypto/hkdf"
	"crypto/mlkem"
	"crypto/rand"
	"crypto/sha256"
	"crypto/x509"
	"encoding/base64"
	"encoding/hex"
	"encoding/pem"
	"errors"
)

// Managed databases (phase 17.3d): a database password is sealed to the
// public key of the cluster's agent certificate the moment it is saved, and
// only the sealed form is kept. core-api cannot open it again; only that
// cluster's agents, holding collector.key, can (agent src/dbseal.rs).
//
// ECIES over P-256: an ephemeral key agrees a secret with the cluster's key,
// HKDF-SHA256 (salt = ephemeral point || cluster point, info "artemis-dbm-v1")
// derives an AES-256-GCM key, and the associated data binds the box to the
// entry it belongs to.
//
// Version 2 is hybrid: once the agent has announced an ML-KEM-768 key (agent
// 0.22), the secret is agreed with both, so a box recorded today does not open
// for a quantum computer that breaks P-256 later. HKDF takes the ECDH secret ||
// the ML-KEM secret, the salt also covers the ML-KEM ciphertext and public
// key, and the info is "artemis-dbm-v2". Older agents get version 1.

// SealedBox is a sealed password as stored and as the agent receives it.
type SealedBox struct {
	V   int    `json:"v"`
	EPK string `json:"epk"`
	// KEM is the ML-KEM-768 ciphertext, in version 2 only.
	KEM   string `json:"kem,omitempty"`
	Nonce string `json:"nonce"`
	CT    string `json:"ct"`
}

const (
	sealInfo       = "artemis-dbm-v1"
	sealInfoHybrid = "artemis-dbm-v2"
)

// AgentKey is what a cluster's passwords are sealed to.
type AgentKey struct {
	// Point is the P-256 public point of the agent's certificate, or the one
	// the agent announced when its certificate is ML-DSA.
	Point []byte
	// KEM is the ML-KEM-768 public key the agent announced; empty before
	// agent 0.22.
	KEM []byte
}

// Fingerprint names what a box sealed now needs to be opened.
func (k AgentKey) Fingerprint() string {
	return KeyFingerprint(append(append([]byte{}, k.Point...), k.KEM...))
}

// Opens tells whether the agent still opens a box sealed under fingerprint: its
// P-256 key alone opens the boxes from before it had an ML-KEM key.
func (k AgentKey) Opens(fingerprint string) bool {
	return fingerprint == k.Fingerprint() || fingerprint == KeyFingerprint(k.Point)
}

// agentKEMKey reads an announced ML-KEM key; nil when there is none or it is
// not one, and then passwords are sealed with P-256 alone.
func agentKEMKey(announced string) []byte {
	key, err := base64.StdEncoding.DecodeString(announced)
	if err != nil {
		return nil
	}
	if _, err := mlkem.NewEncapsulationKey768(key); err != nil {
		return nil
	}
	return key
}

// ErrNoAgentKey: the cluster's agent has not checked in with a certificate yet.
var ErrNoAgentKey = errors.New("the cluster's agent has not reported its key yet")

// AgentKeyFromCertificate is the P-256 public point (uncompressed) of an
// agent certificate in PEM, and its fingerprint.
func AgentKeyFromCertificate(certPEM string) ([]byte, string, error) {
	block, _ := pem.Decode([]byte(certPEM))
	if block == nil {
		return nil, "", errors.New("no certificate")
	}
	cert, err := x509.ParseCertificate(block.Bytes)
	if err != nil {
		return nil, "", err
	}
	pub, ok := cert.PublicKey.(*ecdsa.PublicKey)
	if !ok {
		return nil, "", errors.New("the agent's key is not ECDSA")
	}
	key, err := pub.ECDH()
	if err != nil || key.Curve() != ecdh.P256() {
		return nil, "", errors.New("the agent's key is not P-256")
	}
	point := key.Bytes()
	return point, KeyFingerprint(point), nil
}

// agentPoint is the P-256 point a cluster's passwords are sealed to. An
// announced one counts only beside a certificate that has none; the request
// that carries it is signed with that certificate's key.
func agentPoint(certPEM, announced string) ([]byte, error) {
	point, _, err := AgentKeyFromCertificate(certPEM)
	if err == nil || announced == "" {
		return point, err
	}
	if point, err = base64.StdEncoding.DecodeString(announced); err != nil {
		return nil, err
	}
	if _, err := ecdh.P256().NewPublicKey(point); err != nil {
		return nil, err
	}
	return point, nil
}

// KeyFingerprint names a public point.
func KeyFingerprint(point []byte) string {
	sum := sha256.Sum256(point)
	return hex.EncodeToString(sum[:8])
}

// SealForAgent seals plain to the cluster's key for aad.
func SealForAgent(plain string, to AgentKey, aad string) (SealedBox, error) {
	recipient, err := ecdh.P256().NewPublicKey(to.Point)
	if err != nil {
		return SealedBox{}, ErrNoAgentKey
	}
	ephemeral, err := ecdh.P256().GenerateKey(rand.Reader)
	if err != nil {
		return SealedBox{}, err
	}
	shared, err := ephemeral.ECDH(recipient)
	if err != nil {
		return SealedBox{}, err
	}
	epk := ephemeral.PublicKey().Bytes()
	box := SealedBox{V: 1, EPK: base64.StdEncoding.EncodeToString(epk)}
	salt, info := append(append([]byte{}, epk...), recipient.Bytes()...), sealInfo
	if len(to.KEM) > 0 {
		kem, err := mlkem.NewEncapsulationKey768(to.KEM)
		if err != nil {
			return SealedBox{}, err
		}
		secret, ct := kem.Encapsulate()
		box.V, box.KEM = 2, base64.StdEncoding.EncodeToString(ct)
		shared, info = append(shared, secret...), sealInfoHybrid
		salt = append(append(salt, ct...), to.KEM...)
	}
	return box.seal(plain, shared, salt, info, aad)
}

// seal fills in the encrypted part of a box whose key parts are set.
func (box SealedBox) seal(plain string, shared, salt []byte, info, aad string) (SealedBox, error) {
	key, err := hkdf.Key(sha256.New, shared, salt, info, 32)
	if err != nil {
		return SealedBox{}, err
	}
	block, err := aes.NewCipher(key)
	if err != nil {
		return SealedBox{}, err
	}
	gcm, err := cipher.NewGCM(block)
	if err != nil {
		return SealedBox{}, err
	}
	nonce := make([]byte, gcm.NonceSize())
	if _, err := rand.Read(nonce); err != nil {
		return SealedBox{}, err
	}
	ct := gcm.Seal(nil, nonce, []byte(plain), []byte(aad))
	box.Nonce, box.CT = base64.StdEncoding.EncodeToString(nonce), base64.StdEncoding.EncodeToString(ct)
	return box, nil
}
