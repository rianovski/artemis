package httpapi

import (
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
)

// fakeTFS is the feed and the repository: it records what it was asked and
// challenges any request without the server's token, as git does.
func fakeTFS(t *testing.T, hits *int32) *httptest.Server {
	t.Helper()
	return httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		atomic.AddInt32(hits, 1)
		if _, pass, ok := r.BasicAuth(); !ok || pass != "server-pat" {
			w.Header().Set("WWW-Authenticate", `Basic realm="tfs"`)
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		if r.Header.Get("Cookie") != "" {
			t.Errorf("a client cookie reached git")
		}
		switch {
		case r.URL.Path == "/feed/com/example/artemis/artemis-mobile/0.4.0/artemis-mobile-0.4.0.pom":
			io.WriteString(w, "<project/>")
		case r.URL.Path == "/feed/com/example/artemis/artemis-mobile/maven-metadata.xml":
			io.WriteString(w, "<metadata/>")
		case r.URL.Path == "/git/info/refs" && r.URL.RawQuery == "service=git-upload-pack":
			w.Header().Set("Content-Type", "application/x-git-upload-pack-advertisement")
			w.Header().Set("Set-Cookie", "tfs=1")
			io.WriteString(w, "001e# service=git-upload-pack\n")
		case r.URL.Path == "/git/git-upload-pack" && r.Method == http.MethodPost:
			body, _ := io.ReadAll(r.Body)
			w.Header().Set("Content-Type", "application/x-git-upload-pack-result")
			io.WriteString(w, "PACK:"+string(body)+":"+r.Header.Get("Git-Protocol"))
		default:
			http.NotFound(w, r)
		}
	}))
}

func sdkMirror(upstream string, token string) *SDKMirrorHandler {
	return NewSDKMirrorHandler(SDKMirrorConfig{FeedURL: upstream + "/feed", GitURL: upstream + "/git", Token: func() string { return token }})
}

func serve(h http.Handler, method, target string, body io.Reader, headers map[string]string) *httptest.ResponseRecorder {
	req := httptest.NewRequest(method, target, body)
	for k, v := range headers {
		req.Header.Set(k, v)
	}
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	return rec
}

func TestTheSDKIsReadFromTheFeedWithTheServersToken(t *testing.T) {
	var hits int32
	tfs := fakeTFS(t, &hits)
	defer tfs.Close()
	h := sdkMirror(tfs.URL, "server-pat")
	pom := sdkMavenPrefix + "artemis-mobile/0.4.0/artemis-mobile-0.4.0.pom"
	for i := 0; i < 2; i++ {
		rec := serve(h, http.MethodGet, pom, nil, map[string]string{"Cookie": "session=x", "Authorization": "Bearer someone"})
		if rec.Code != http.StatusOK || rec.Body.String() != "<project/>" || !strings.Contains(rec.Header().Get("Cache-Control"), "immutable") {
			t.Fatalf("pom: %d %q %v", rec.Code, rec.Body.String(), rec.Header())
		}
	}
	if hits != 1 {
		t.Fatalf("a version's file is read from git once, then kept: %d reads", hits)
	}
	if rec := serve(h, http.MethodGet, sdkMavenPrefix+"artemis-mobile/maven-metadata.xml", nil, nil); rec.Code != http.StatusOK || rec.Header().Get("Cache-Control") != "no-cache" {
		t.Fatalf("metadata: %d %v", rec.Code, rec.Header())
	}
	if rec := serve(h, http.MethodHead, pom, nil, nil); rec.Code != http.StatusOK || rec.Body.Len() != 0 {
		t.Fatalf("HEAD: %d", rec.Code)
	}
	if rec := serve(h, http.MethodGet, sdkMavenPrefix+"artemis-mobile/0.9.9/artemis-mobile-0.9.9.pom", nil, nil); rec.Code != http.StatusNotFound {
		t.Fatalf("an unknown version: %d", rec.Code)
	}
}

func TestOnlyTheSDKsOwnPathsAreServed(t *testing.T) {
	var hits int32
	tfs := fakeTFS(t, &hits)
	defer tfs.Close()
	h := sdkMirror(tfs.URL, "server-pat")
	for _, target := range []string{
		sdkMavenPrefix + "other-lib/1.0/other-lib-1.0.pom",          // another artifact of the feed
		sdkMavenPrefix + "artemis-mobile/../../../x/1/x.pom",        // out of the group
		sdkMavenPrefix + "artemis-mobile/0.4.0",                     // a version is no file
		sdkMavenPrefix + "artemis-mobile/%2e%2e/artemis-mobile.pom", // encoded ..
		sdkMavenPrefix + "artemis-mobile/0.4.0/a/b",                 // deeper
	} {
		if rec := serve(h, http.MethodGet, target, nil, nil); rec.Code != http.StatusNotFound {
			t.Errorf("%s answered %d", target, rec.Code)
		}
	}
	if rec := serve(h, http.MethodPut, sdkMavenPrefix+"artemis-mobile/0.4.0/artemis-mobile-0.4.0.pom", strings.NewReader("x"), nil); rec.Code != http.StatusMethodNotAllowed {
		t.Errorf("publishing: %d", rec.Code)
	}
	if rec := serve(h, http.MethodGet, sdkGitPrefix+"info/refs?service=git-receive-pack", nil, nil); rec.Code != http.StatusForbidden {
		t.Errorf("a push is refused: %d", rec.Code)
	}
	if hits != 0 {
		t.Fatalf("a refused request reached git %d times", hits)
	}
}

func TestGitFetchIsForwardedAndNeverAsksForAPassword(t *testing.T) {
	var hits int32
	tfs := fakeTFS(t, &hits)
	defer tfs.Close()
	h := sdkMirror(tfs.URL, "server-pat")
	refs := serve(h, http.MethodGet, sdkGitPrefix+"info/refs?service=git-upload-pack", nil, map[string]string{"Git-Protocol": "version=2"})
	if refs.Code != http.StatusOK || refs.Header().Get("Content-Type") != "application/x-git-upload-pack-advertisement" || refs.Header().Get("Set-Cookie") != "" {
		t.Fatalf("refs: %d %v", refs.Code, refs.Header())
	}
	pack := serve(h, http.MethodPost, sdkGitPrefix+"git-upload-pack", strings.NewReader("want abc"),
		map[string]string{"Content-Type": "application/x-git-upload-pack-request", "Git-Protocol": "version=2"})
	if pack.Code != http.StatusOK || pack.Body.String() != "PACK:want abc:version=2" {
		t.Fatalf("upload-pack: %d %q", pack.Code, pack.Body.String())
	}
	if rec := serve(h, http.MethodPost, sdkGitPrefix+"git-upload-pack", strings.NewReader("x"), map[string]string{"Content-Type": "text/plain"}); rec.Code != http.StatusBadRequest {
		t.Fatalf("not a fetch: %d", rec.Code)
	}

	// A token git refuses: the client gets 502, never git' challenge.
	bad := sdkMirror(tfs.URL, "expired")
	for _, rec := range []*httptest.ResponseRecorder{
		serve(bad, http.MethodGet, sdkGitPrefix+"info/refs?service=git-upload-pack", nil, nil),
		serve(bad, http.MethodGet, sdkMavenPrefix+"artemis-mobile/0.4.0/artemis-mobile-0.4.0.pom", nil, nil),
	} {
		if rec.Code != http.StatusBadGateway || rec.Header().Get("WWW-Authenticate") != "" || strings.Contains(rec.Body.String(), "tfs") {
			t.Fatalf("refused upstream: %d %v %q", rec.Code, rec.Header(), rec.Body.String())
		}
	}
}
