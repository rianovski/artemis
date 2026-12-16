package secretbox

import (
	"crypto/rand"
	"encoding/base64"
	"testing"
)

func newKey(t *testing.T) string {
	t.Helper()
	k := make([]byte, 32)
	if _, err := rand.Read(k); err != nil {
		t.Fatal(err)
	}
	return base64.StdEncoding.EncodeToString(k)
}

func TestRoundTrip(t *testing.T) {
	b, err := New(newKey(t))
	if err != nil {
		t.Fatal(err)
	}
	sealed, err := b.Encrypt("token-123")
	if err != nil {
		t.Fatal(err)
	}
	if got, err := b.Decrypt(sealed); err != nil || got != "token-123" {
		t.Fatalf("Decrypt = %q, %v", got, err)
	}
	other, _ := New(newKey(t))
	if _, err := other.Decrypt(sealed); err == nil {
		t.Fatal("another key opened the box")
	}
}

func TestBadKeys(t *testing.T) {
	for _, k := range []string{"", "not base64!", base64.StdEncoding.EncodeToString([]byte("short"))} {
		if _, err := New(k); err == nil {
			t.Errorf("New(%q) accepted", k)
		}
	}
}
