package httpapi

import (
	"archive/tar"
	"archive/zip"
	"bytes"
	"compress/gzip"
	"context"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"artemis-insight/internal/observability/artemis"
)

type fakeHostsTokens map[string]bool

func (f fakeHostsTokens) HostsTokenLive(_ context.Context, token string) (bool, error) {
	return f[token], nil
}

type fakeHostPackages struct{ body []byte }

func (fakeHostPackages) Latest(context.Context) (artemis.AgentRelease, error) {
	return artemis.AgentRelease{Version: "v0.19.1"}, nil
}

func (fakeHostPackages) Package(_ context.Context, version, osName string) (artemis.HostPackage, error) {
	return artemis.HostPackage{Version: version, OS: osName, Digest: "sha256:ab"}, nil
}

func (f fakeHostPackages) OpenPackage(context.Context, artemis.HostPackage) (io.ReadCloser, error) {
	return io.NopCloser(bytes.NewReader(f.body)), nil
}

func windowsLayer(t *testing.T) []byte {
	t.Helper()
	var buf bytes.Buffer
	gz := gzip.NewWriter(&buf)
	tw := tar.NewWriter(gz)
	for name, body := range map[string]string{"artemis-sensor.exe": "MZ", "install.ps1": "param()"} {
		if err := tw.WriteHeader(&tar.Header{Name: name, Mode: 0o755, Size: int64(len(body)), Typeflag: tar.TypeReg}); err != nil {
			t.Fatal(err)
		}
		_, _ = tw.Write([]byte(body))
	}
	_ = tw.Close()
	_ = gz.Close()
	return buf.Bytes()
}

func TestHostInstallScriptsAndPackage(t *testing.T) {
	h := NewArtemisHostInstallHandler(fakeHostsTokens{"aet_live": true}, fakeHostPackages{body: windowsLayer(t)})
	get := func(path, token string) *httptest.ResponseRecorder {
		r := httptest.NewRequest(http.MethodGet, "https://insight.example"+path, nil)
		if token != "" {
			r.Header.Set("Authorization", "Bearer "+token)
		}
		w := httptest.NewRecorder()
		h.ServeHTTP(w, r)
		return w
	}

	sh := get(HostInstallShPath, "")
	if sh.Code != http.StatusOK || !strings.Contains(sh.Body.String(), "https://insight.example/api/public/artemis/host-package?os=linux") {
		t.Fatalf("install.sh: %d %s", sh.Code, sh.Body)
	}
	ps := get(HostInstallPs1Path, "").Body.String()
	if !strings.Contains(ps, "os=windows&format=zip") || !strings.Contains(ps, "\r\n") || strings.Contains(ps, "{{BASE}}") {
		t.Fatalf("install.ps1: %q", ps)
	}

	for _, token := range []string{"", "aet_expired"} {
		if w := get(HostPackagePath+"?os=windows", token); w.Code != http.StatusForbidden {
			t.Fatalf("token %q: %d", token, w.Code)
		}
	}
	w := get(HostPackagePath+"?os=windows&format=zip", "aet_live")
	if w.Code != http.StatusOK || w.Header().Get("Content-Type") != "application/zip" {
		t.Fatalf("zip: %d %s", w.Code, w.Header())
	}
	zr, err := zip.NewReader(bytes.NewReader(w.Body.Bytes()), int64(w.Body.Len()))
	if err != nil {
		t.Fatal(err)
	}
	names := map[string]bool{}
	for _, f := range zr.File {
		names[f.Name] = true
	}
	if !names["artemis-sensor.exe"] || !names["install.ps1"] || len(names) != 2 {
		t.Fatalf("zip entries: %v", names)
	}
	if w := get(HostPackagePath+"?os=solaris", "aet_live"); w.Code != http.StatusBadRequest {
		t.Fatalf("bad os: %d", w.Code)
	}
}

func TestHostPackageByUpdateLink(t *testing.T) {
	links := artemis.NewHostPackageLinks("https://insight.example", HostPackagePath, artemis.RegistryLogin{Username: "u", Password: "p"})
	h := NewArtemisHostInstallHandler(fakeHostsTokens{}, fakeHostPackages{body: []byte("layer")}).WithLinks(links)
	get := func(url string) *httptest.ResponseRecorder {
		w := httptest.NewRecorder()
		h.ServeHTTP(w, httptest.NewRequest(http.MethodGet, url, nil))
		return w
	}
	link := links.Link("v0.21.0", "linux")
	// More hosts than installs are allowed in a minute.
	for range artemisEnrollPerMinute + 5 {
		if w := get(link); w.Code != http.StatusOK || w.Body.String() != "layer" {
			t.Fatalf("link: %d %s", w.Code, w.Body)
		}
	}
	if w := get(strings.Replace(link, "v0.21.0", "v0.20.0", 1)); w.Code != http.StatusForbidden {
		t.Fatalf("changed link: %d", w.Code)
	}
}

func TestPublicBaseRefusesOddHosts(t *testing.T) {
	r := httptest.NewRequest(http.MethodGet, "/", nil)
	r.Header.Set("X-Forwarded-Host", "evil.example; rm -rf /")
	if got := publicBase(r); got != "https://insight.example.com" {
		t.Fatalf("publicBase = %q", got)
	}
}
