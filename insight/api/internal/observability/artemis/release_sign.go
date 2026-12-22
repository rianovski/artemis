package artemis

import (
	"context"
	"crypto/ed25519"
	_ "embed"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
)

// Agent releases are signed with a key only their publisher holds
// (sensor/crates/release). The signatures of release vX.Y.Z are annotations
// of the tag vX.Y.Z.sig in the same repository. Artemis Insight checks a host
// package before it hands it out, and passes signatures on to the agents,
// which check them again with the keys built into them: neither the registry
// nor Artemis Insight can make an agent run something else.

//go:embed release_keys.txt
var releaseKeyFile string

// ErrUnsignedRelease is a release without a signature by a known key.
var ErrUnsignedRelease = errors.New("artemis: the release is not signed by a known key")

// ReleaseSignatures finds the signature of an agent image.
type ReleaseSignatures interface {
	ImageSignature(ctx context.Context, image string) (string, error)
}

// releaseKeys reads one base64 Ed25519 public key per line; # starts a
// comment. A line that is not a key stays as one nothing verifies with, so a
// typing error never turns checking off.
func releaseKeys(text string) []ed25519.PublicKey {
	var keys []ed25519.PublicKey
	for _, line := range strings.Split(text, "\n") {
		line, _, _ = strings.Cut(line, "#")
		if line = strings.TrimSpace(line); line == "" {
			continue
		}
		key, err := base64.StdEncoding.DecodeString(line)
		if err != nil || len(key) != ed25519.PublicKeySize {
			key = nil
		}
		keys = append(keys, key)
	}
	return keys
}

func releaseMessage(kind, version, digest string) []byte {
	return []byte("artemis release v1\n" + kind + "\n" + version + "\n" + strings.ToLower(strings.TrimPrefix(digest, "sha256:")) + "\n")
}

// ImageSignature is the signature of a release image named by its digest.
func (r *RegistryReleases) ImageSignature(ctx context.Context, image string) (string, error) {
	_, digest, ok := strings.Cut(image, "@")
	if !ok || imageRepository(image) != r.repository {
		return "", ErrUnsignedRelease
	}
	return r.signature(ctx, "image", ImageVersion(image), digest)
}

// signature reads and checks one signature. Without release keys it is "".
func (r *RegistryReleases) signature(ctx context.Context, kind, version, digest string) (string, error) {
	if len(r.keys) == 0 {
		return "", nil
	}
	id := kind + " " + version + " " + digest
	r.pkgMu.Lock()
	known := r.signatures[id]
	r.pkgMu.Unlock()
	if known != "" {
		return known, nil
	}
	host, path, ok := strings.Cut(r.repository, "/")
	if !ok || !IsAgentRelease(version) {
		return "", ErrUnsignedRelease
	}
	body, _, err := r.get(ctx, "https://"+host+"/v2/"+path+"/manifests/"+version+".sig", "")
	if err != nil {
		return "", fmt.Errorf("%w: %s: %w", ErrUnsignedRelease, version, err)
	}
	var manifest struct {
		Annotations map[string]string `json:"annotations"`
	}
	if err := json.Unmarshal(body, &manifest); err != nil {
		return "", fmt.Errorf("%w: %s: %w", ErrUnsignedRelease, version, err)
	}
	signature := manifest.Annotations["artemis.signature."+kind]
	raw, err := base64.StdEncoding.DecodeString(signature)
	if err != nil || !r.signedBy(releaseMessage(kind, version, digest), raw) {
		return "", fmt.Errorf("%w: %s (%s)", ErrUnsignedRelease, version, kind)
	}
	r.pkgMu.Lock()
	if r.signatures == nil {
		r.signatures = map[string]string{}
	}
	r.signatures[id] = signature
	r.pkgMu.Unlock()
	return signature, nil
}

func (r *RegistryReleases) signedBy(message, signature []byte) bool {
	for _, key := range r.keys {
		if len(key) == ed25519.PublicKeySize && ed25519.Verify(key, message, signature) {
			return true
		}
	}
	return false
}
