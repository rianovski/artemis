package artemis

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"testing"
)

// A key and signatures made with `artemis-release`, so that both sides keep
// signing the same message.
const (
	testReleaseKey     = "540DUElRLWI3RsFrmMSvGqqbI5beHXwA5lVdL11Dokk="
	testReleaseVersion = "v1.2.3"
	testLinuxSignature = "A5nuzHqcfehmvF6Voj1TVqmOJCqMrZbXag4icQooAxLHflEzU8GyJ/C3gHu3T2qPBUfv86oNwckPL96N1gtFCw=="
	testImageSignature = "vYwAJtsWdMWwc1ZQaEInviygMUWZi5S6Ou3N3X4cG/iqMyq8iidSFxDled/823SrXDWcOnB4MsHpyUr4Gz/oDw=="
)

var testReleaseDigest = "sha256:" + strings.Repeat("ab", 32)

func signedRegistry(t *testing.T, layer string, annotations map[string]string) (*RegistryReleases, *int) {
	t.Helper()
	asked := 0
	server := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		answer := func(v any) { _ = json.NewEncoder(w).Encode(v) }
		switch r.URL.Path {
		case "/v2/a/host/manifests/v1.2.3":
			answer(map[string]any{"manifests": []any{map[string]any{"digest": "sha256:linux", "platform": map[string]string{"os": "linux", "architecture": "amd64"}}}})
		case "/v2/a/host/manifests/sha256:linux":
			answer(map[string]any{"layers": []any{map[string]any{"digest": layer, "size": 7}}})
		case "/v2/a/host/manifests/v1.2.3.sig":
			asked++
			if annotations == nil {
				http.NotFound(w, r)
				return
			}
			answer(map[string]any{"annotations": annotations})
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(server.Close)
	releases := NewRegistryReleases(strings.TrimPrefix(server.URL, "https://") + "/a/host")
	releases.client = server.Client()
	releases.keys = releaseKeys("# test\n" + testReleaseKey + " # current\n")
	return releases, &asked
}

func TestHostPackageNeedsItsSignature(t *testing.T) {
	ctx := context.Background()
	good := map[string]string{"artemis.signature.linux": testLinuxSignature}
	releases, asked := signedRegistry(t, testReleaseDigest, good)
	for range 2 {
		p, err := releases.Package(ctx, testReleaseVersion, "linux")
		if err != nil || p.Signature != testLinuxSignature {
			t.Fatalf("package = %+v, %v", p, err)
		}
	}
	if *asked != 1 {
		t.Fatalf("signature read %d times", *asked)
	}
	e := (&Enrollment{}).WithHostReleases(releases)
	update := e.hostUpdate(ctx, AgentCluster{UpdateTo: "x/host:v1.2.3"}, HostReport{OS: "linux", Arch: "x86_64", Version: "v1.2.2"})
	if update == nil || update.Signature != testLinuxSignature {
		t.Fatalf("update = %+v", update)
	}

	for name, c := range map[string]struct {
		layer       string
		annotations map[string]string
	}{
		"no signature":   {testReleaseDigest, nil},
		"another kind":   {testReleaseDigest, map[string]string{"artemis.signature.linux": testImageSignature}},
		"another digest": {"sha256:" + strings.Repeat("ac", 32), good},
		"not a base64":   {testReleaseDigest, map[string]string{"artemis.signature.linux": "?"}},
	} {
		releases, _ := signedRegistry(t, c.layer, c.annotations)
		if p, err := releases.Package(ctx, testReleaseVersion, "linux"); !errors.Is(err, ErrUnsignedRelease) {
			t.Errorf("%s: %+v, %v", name, p, err)
		}
	}

	// Without a release key everything works as before.
	releases, asked = signedRegistry(t, testReleaseDigest, nil)
	releases.keys = nil
	if p, err := releases.Package(ctx, testReleaseVersion, "linux"); err != nil || p.Signature != "" || *asked != 0 {
		t.Fatalf("unsigned: %+v, %v", p, err)
	}
	// A line that is no key must not count as "no key".
	releases.keys = releaseKeys("oops")
	if _, err := releases.Package(ctx, testReleaseVersion, "linux"); err == nil {
		// The package was cached above; the signature is what matters here.
		if _, err := releases.signature(ctx, "linux", testReleaseVersion, testReleaseDigest); err == nil {
			t.Fatal("an unreadable key turned checking off")
		}
	}
}

func TestImageSignature(t *testing.T) {
	ctx := context.Background()
	releases, _ := signedRegistry(t, "", map[string]string{"artemis.signature.image": testImageSignature})
	image := fmt.Sprintf("%s:%s@%s", releases.repository, testReleaseVersion, testReleaseDigest)
	if s, err := releases.ImageSignature(ctx, image); err != nil || s != testImageSignature {
		t.Fatalf("signature = %q, %v", s, err)
	}
	for _, bad := range []string{releases.repository + ":" + testReleaseVersion, "elsewhere/a/host:v1.2.3@" + testReleaseDigest} {
		if s, err := releases.ImageSignature(ctx, bad); err == nil {
			t.Errorf("%s: %q", bad, s)
		}
	}
}

// The agents' keys and Artemis Insight's are one list.
func TestReleaseKeysMatchTheAgents(t *testing.T) {
	agents, err := os.ReadFile("../../../../../sensor/crates/release/keys.txt")
	if errors.Is(err, os.ErrNotExist) {
		t.Skip("built without the sensor's sources")
	}
	if err != nil {
		t.Fatal(err)
	}
	if string(agents) != releaseKeyFile {
		t.Fatal("release_keys.txt differs from sensor/crates/release/keys.txt: copy it")
	}
	for _, key := range releaseKeys(releaseKeyFile) {
		if key == nil {
			t.Fatal("release_keys.txt holds a line that is not a key")
		}
	}
}
