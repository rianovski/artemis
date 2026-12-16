package artemis

import (
	"crypto/aes"
	"crypto/cipher"
	"crypto/ecdh"
	"crypto/ecdsa"
	"crypto/hkdf"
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

// SealedBox is a sealed password as stored and as the agent receives it.
type SealedBox struct {
	V     int    `json:"v"`
	EPK   string `json:"epk"`
	Nonce string `json:"nonce"`
	CT    string `json:"ct"`
}

const sealInfo = "artemis-dbm-v1"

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

// KeyFingerprint names a public point.
func KeyFingerprint(point []byte) string {
	sum := sha256.Sum256(point)
	return hex.EncodeToString(sum[:8])
}

// SealForAgent seals plain to the cluster's public point for aad.
func SealForAgent(plain string, point []byte, aad string) (SealedBox, error) {
	recipient, err := ecdh.P256().NewPublicKey(point)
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
	return sealWith(plain, ephemeral.PublicKey().Bytes(), shared, recipient.Bytes(), aad)
}

func sealWith(plain string, epk, shared, recipient []byte, aad string) (SealedBox, error) {
	salt := append(append([]byte{}, epk...), recipient...)
	key, err := hkdf.Key(sha256.New, shared, salt, sealInfo, 32)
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
	enc := base64.StdEncoding.EncodeToString
	return SealedBox{V: 1, EPK: enc(epk), Nonce: enc(nonce), CT: enc(ct)}, nil
}
