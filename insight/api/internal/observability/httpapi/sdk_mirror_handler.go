package httpapi

import (
	"bytes"
	"context"
	"errors"
	"io"
	"log/slog"
	"net/http"
	"path"
	"regexp"
	"strings"
	"sync"
	"time"
)

// The Artemis Mobile SDKs, read without a login: an app team adds
// Artemis Insight as a Maven repository (Android) or a package URL (iOS) and
// needs no git account or token. Nothing is stored here; each request is
// forwarded to the Lab feed or the SDK's git repository with the
// server's own token, read-only, and only for the SDK's own paths:
//
//	/api/public/sdk/maven/com/example/artemis/<artifact>/<version>/<file>
//	/api/public/sdk/maven/com/example/artemis/<artifact>/maven-metadata.xml
//	/api/public/sdk/ios/artemis-mobile-ios.git/info/refs?service=git-upload-pack
//	/api/public/sdk/ios/artemis-mobile-ios.git/git-upload-pack   (POST)
//
// Pushing (git-receive-pack) is not a route, any other artifact or repository
// is refused, and the upstream's own authentication challenge never reaches
// the client, so git and Gradle never ask anyone for a password.
const (
	sdkMavenPrefix = "/api/public/sdk/maven/com/example/artemis/"
	sdkGitPrefix   = "/api/public/sdk/ios/artemis-mobile-ios.git/"
)

// SDKMirrorRoutes are the fixed-depth paths above (the router has no catch-all).
var SDKMirrorRoutes = []string{
	sdkMavenPrefix + "{artifact}/{version}/{file}",
	sdkMavenPrefix + "{artifact}/{file}",
	sdkGitPrefix + "info/refs",
	sdkGitPrefix + "git-upload-pack",
}

// sdkArtifacts are the only artifacts served: the library, the Gradle plugin
// and the plugin's marker, which `plugins { id("com.example.artemis") }` resolves.
var sdkArtifacts = map[string]bool{
	"artemis-mobile":                    true,
	"artemis-gradle-plugin":             true,
	"com.example.artemis.gradle.plugin": true,
}

var sdkSegment = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$`)

const (
	sdkMaxFile       = 64 << 20 // an artifact read whole (cached or not)
	sdkMaxCached     = 8 << 20  // a file kept in memory
	sdkCacheBudget   = 96 << 20 // all files kept
	sdkMaxGitRequest = 4 << 20  // an upload-pack request (wants and haves)
	sdkConcurrent    = 16
)

// SDKMirrorConfig says where the SDK lives and with which token it is read.
type SDKMirrorConfig struct {
	// FeedURL is the Maven feed, e.g. https://tfs…/_packaging/artemis/maven/v1.
	FeedURL string
	// GitURL is the iOS SDK repository, e.g. https://tfs…/observability/_git/artemis-mobile-ios.
	GitURL string
	// Token is read on every request, so a rotated token needs no restart.
	Token  func() string
	Client *http.Client
}

// SDKMirrorHandler forwards the SDKs' read-only paths; see the package comment above.
type SDKMirrorHandler struct {
	cfg   SDKMirrorConfig
	slots chan struct{}

	mu     sync.Mutex
	cached map[string]sdkFile
	size   int
}

type sdkFile struct {
	body        []byte
	contentType string
}

func NewSDKMirrorHandler(cfg SDKMirrorConfig) *SDKMirrorHandler {
	if cfg.Client == nil {
		cfg.Client = &http.Client{Timeout: 2 * time.Minute}
	}
	cfg.FeedURL = strings.TrimRight(cfg.FeedURL, "/")
	cfg.GitURL = strings.TrimRight(cfg.GitURL, "/")
	return &SDKMirrorHandler{cfg: cfg, slots: make(chan struct{}, sdkConcurrent), cached: map[string]sdkFile{}}
}

func (h *SDKMirrorHandler) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	select {
	case h.slots <- struct{}{}:
		defer func() { <-h.slots }()
	default:
		w.Header().Set("Retry-After", "5")
		http.Error(w, "busy, try again shortly", http.StatusServiceUnavailable)
		return
	}
	switch {
	case strings.HasPrefix(r.URL.Path, sdkMavenPrefix):
		h.maven(w, r)
	case r.URL.Path == sdkGitPrefix+"info/refs":
		h.gitRefs(w, r)
	case r.URL.Path == sdkGitPrefix+"git-upload-pack":
		h.gitUploadPack(w, r)
	default:
		http.NotFound(w, r)
	}
}

// mavenPath is the feed path for a request, or "" when it is not one of the SDK's.
func mavenPath(urlPath string) (string, bool) {
	rest := strings.TrimPrefix(urlPath, sdkMavenPrefix)
	parts := strings.Split(rest, "/")
	if len(parts) < 2 || len(parts) > 3 || !sdkArtifacts[parts[0]] {
		return "", false
	}
	for _, p := range parts {
		if !sdkSegment.MatchString(p) || strings.Contains(p, "..") {
			return "", false
		}
	}
	// Under the artifact only its metadata (and its checksums) sits at depth 2.
	if len(parts) == 2 && !strings.HasPrefix(parts[1], "maven-metadata.xml") {
		return "", false
	}
	// A version's files are immutable (the feed refuses a version twice).
	return "com/example/artemis/" + rest, len(parts) == 3
}

func (h *SDKMirrorHandler) maven(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodGet && r.Method != http.MethodHead {
		writeMethodNotAllowed(w, "GET, HEAD")
		return
	}
	feedPath, immutable := mavenPath(r.URL.Path)
	if feedPath == "" || h.cfg.FeedURL == "" {
		http.NotFound(w, r)
		return
	}
	if file, ok := h.fromCache(feedPath); ok {
		writeSDKFile(w, r, file, immutable)
		return
	}
	req, err := http.NewRequestWithContext(r.Context(), http.MethodGet, h.cfg.FeedURL+"/"+feedPath, nil)
	if err != nil {
		http.NotFound(w, r)
		return
	}
	h.authorize(req)
	resp, err := h.cfg.Client.Do(req)
	if err != nil {
		h.fail(w, r, "sdk feed", err)
		return
	}
	defer resp.Body.Close()
	switch {
	case resp.StatusCode == http.StatusNotFound:
		http.NotFound(w, r)
		return
	case resp.StatusCode != http.StatusOK:
		h.fail(w, r, "sdk feed", errors.New(resp.Status))
		return
	}
	body, err := io.ReadAll(io.LimitReader(resp.Body, sdkMaxFile+1))
	if err != nil || len(body) > sdkMaxFile {
		h.fail(w, r, "sdk feed", errors.New("artifact too large or unreadable"))
		return
	}
	file := sdkFile{body: body, contentType: mavenContentType(feedPath)}
	if immutable {
		h.keep(feedPath, file)
	}
	writeSDKFile(w, r, file, immutable)
}

func mavenContentType(p string) string {
	switch path.Ext(p) {
	case ".pom", ".xml":
		return "application/xml"
	case ".module", ".json":
		return "application/json"
	case ".jar", ".aar":
		return "application/java-archive"
	case ".sha1", ".sha256", ".sha512", ".md5", ".asc":
		return "text/plain; charset=utf-8"
	}
	return "application/octet-stream"
}

func writeSDKFile(w http.ResponseWriter, r *http.Request, file sdkFile, immutable bool) {
	w.Header().Set("Content-Type", file.contentType)
	w.Header().Set("X-Content-Type-Options", "nosniff")
	if immutable {
		w.Header().Set("Cache-Control", "public, max-age=86400, immutable")
	} else {
		w.Header().Set("Cache-Control", "no-cache")
	}
	http.ServeContent(w, r, "", time.Time{}, bytes.NewReader(file.body))
}

func (h *SDKMirrorHandler) fromCache(key string) (sdkFile, bool) {
	h.mu.Lock()
	defer h.mu.Unlock()
	f, ok := h.cached[key]
	return f, ok
}

// keep remembers a version's file; when full, everything is dropped and the
// cache starts again (releases are few and small, so this rarely happens).
func (h *SDKMirrorHandler) keep(key string, file sdkFile) {
	if len(file.body) > sdkMaxCached {
		return
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.size+len(file.body) > sdkCacheBudget {
		h.cached, h.size = map[string]sdkFile{}, 0
	}
	if _, ok := h.cached[key]; !ok {
		h.cached[key] = file
		h.size += len(file.body)
	}
}

func (h *SDKMirrorHandler) gitRefs(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodGet {
		writeMethodNotAllowed(w, "GET")
		return
	}
	// Only fetching is served; a push asks for git-receive-pack here first.
	if r.URL.Query().Get("service") != "git-upload-pack" || h.cfg.GitURL == "" {
		http.Error(w, "this repository is read-only", http.StatusForbidden)
		return
	}
	h.forwardGit(w, r, http.MethodGet, "/info/refs?service=git-upload-pack", nil)
}

func (h *SDKMirrorHandler) gitUploadPack(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		writeMethodNotAllowed(w, "POST")
		return
	}
	if h.cfg.GitURL == "" || r.Header.Get("Content-Type") != "application/x-git-upload-pack-request" {
		http.Error(w, "not a git fetch", http.StatusBadRequest)
		return
	}
	body, err := io.ReadAll(io.LimitReader(r.Body, sdkMaxGitRequest+1))
	if err != nil || len(body) > sdkMaxGitRequest {
		http.Error(w, "request too large", http.StatusRequestEntityTooLarge)
		return
	}
	h.forwardGit(w, r, http.MethodPost, "/git-upload-pack", body)
}

// sdkGitHeaders pass to git; nothing else does (no cookie, no authorization).
var sdkGitHeaders = []string{"Accept", "Accept-Encoding", "Content-Type", "Content-Encoding", "Git-Protocol", "User-Agent"}

// sdkGitAnswer are the headers a git client needs back; never WWW-Authenticate.
var sdkGitAnswer = []string{"Content-Type", "Content-Encoding", "Cache-Control", "Expires", "Pragma"}

func (h *SDKMirrorHandler) forwardGit(w http.ResponseWriter, r *http.Request, method, suffix string, body []byte) {
	var reader io.Reader
	if body != nil {
		reader = bytes.NewReader(body)
	}
	req, err := http.NewRequestWithContext(r.Context(), method, h.cfg.GitURL+suffix, reader)
	if err != nil {
		http.NotFound(w, r)
		return
	}
	for _, name := range sdkGitHeaders {
		if v := r.Header.Get(name); v != "" {
			req.Header.Set(name, v)
		}
	}
	h.authorize(req)
	resp, err := h.cfg.Client.Do(req)
	if err != nil {
		h.fail(w, r, "sdk git", err)
		return
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		h.fail(w, r, "sdk git", errors.New(resp.Status))
		return
	}
	for _, name := range sdkGitAnswer {
		if v := resp.Header.Get(name); v != "" {
			w.Header().Set(name, v)
		}
	}
	w.WriteHeader(http.StatusOK)
	_, _ = io.Copy(w, resp.Body)
}

func (h *SDKMirrorHandler) authorize(req *http.Request) {
	if h.cfg.Token == nil {
		return
	}
	if token := strings.TrimSpace(h.cfg.Token()); token != "" {
		req.SetBasicAuth("", token)
	}
}

// fail answers 502 without the cause (logged instead): the client must never
// see the upstream, and a 401 passed on would make git ask for a password.
func (h *SDKMirrorHandler) fail(w http.ResponseWriter, r *http.Request, what string, err error) {
	if !errors.Is(err, context.Canceled) {
		slog.Default().WarnContext(r.Context(), what+" unavailable", slog.String("path", r.URL.Path), slog.String("cause", err.Error()))
	}
	http.Error(w, "the SDK repository is unavailable, try again later", http.StatusBadGateway)
}
