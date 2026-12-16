// Package secretbox seals short secrets (tokens of connected services) for
// storage: AES-256-GCM under ARTEMIS_ENCRYPTION_KEY.
package secretbox

import (
	"crypto/aes"
	"crypto/cipher"
	"crypto/rand"
	"encoding/base64"
	"errors"
	"strings"
)

const prefix = "v1."

// Box encrypts and decrypts with one key.
type Box struct{ aead cipher.AEAD }

// New takes the key as 32 bytes in standard or URL-safe base64.
func New(key string) (*Box, error) {
	key = strings.TrimSpace(key)
	var raw []byte
	var err error
	for _, enc := range []*base64.Encoding{base64.StdEncoding, base64.URLEncoding, base64.RawStdEncoding, base64.RawURLEncoding} {
		if raw, err = enc.DecodeString(key); err == nil {
			break
		}
	}
	if err != nil {
		return nil, errors.New("secretbox: key is not base64")
	}
	if len(raw) != 32 {
		return nil, errors.New("secretbox: key must be 32 bytes")
	}
	block, err := aes.NewCipher(raw)
	if err != nil {
		return nil, err
	}
	aead, err := cipher.NewGCM(block)
	if err != nil {
		return nil, err
	}
	return &Box{aead: aead}, nil
}

// Encrypt returns "v1." and the base64url of nonce and ciphertext.
func (b *Box) Encrypt(plain string) (string, error) {
	nonce := make([]byte, b.aead.NonceSize())
	if _, err := rand.Read(nonce); err != nil {
		return "", err
	}
	sealed := b.aead.Seal(nonce, nonce, []byte(plain), nil)
	return prefix + base64.RawURLEncoding.EncodeToString(sealed), nil
}

// Decrypt opens what Encrypt sealed.
func (b *Box) Decrypt(sealed string) (string, error) {
	if !strings.HasPrefix(sealed, prefix) {
		return "", errors.New("secretbox: unknown format")
	}
	raw, err := base64.RawURLEncoding.DecodeString(sealed[len(prefix):])
	if err != nil {
		return "", errors.New("secretbox: not base64")
	}
	n := b.aead.NonceSize()
	if len(raw) < n {
		return "", errors.New("secretbox: too short")
	}
	plain, err := b.aead.Open(nil, raw[:n], raw[n:], nil)
	if err != nil {
		return "", errors.New("secretbox: cannot open")
	}
	return string(plain), nil
}
