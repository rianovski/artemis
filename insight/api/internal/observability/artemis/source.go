package artemis

// Observability phase 17.0, line of code: a stack frame opened at the commit
// that ran it. The commit and repository come from the span's resource
// (`vcs.*`, set by the pipeline or the APM webhook; `git.*` from a Datadog
// tracer). A link is built only for a repository on an allowed host: span
// attributes are written by the application, so an unchecked URL would let
// any app put a link of its choosing on the page. With a read-only token the
// frame's real path is found in the repository's tree at that commit and a
// few lines around it are shown; without one the page links a guessed path.

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"path"
	"regexp"
	"sort"
	"strings"
	"sync"
	"time"
)

// SourceRef is the code a span ran.
type SourceRef struct {
	Repository string `json:"repository"`
	Commit     string `json:"commit"`
	// TraceID is a trace of the workspace whose spans ran it.
	TraceID string `json:"trace_id,omitempty"`
}

var commitShape = regexp.MustCompile(`^[0-9a-f]{7,40}$`)

// sourceCommitKeys and sourceRepositoryKeys are the resource attributes that
// name the commit and repository a service ran, OpenTelemetry's first, then
// Datadog's. Trace rows keep them (spanResourceKeys) so SourceOf can read them.
var (
	sourceCommitKeys     = []string{"vcs.ref.head.revision", "vcs.repository.ref.revision", "git.commit.sha"}
	sourceRepositoryKeys = []string{"vcs.repository.url.full", "git.repository_url", "git.repository.url"}
)

// SourceOf reads the commit and repository from a span's resource, or nil.
func SourceOf(resource map[string]string) *SourceRef {
	pick := func(keys ...string) string {
		for _, k := range keys {
			if v := strings.TrimSpace(resource[k]); v != "" {
				return v
			}
		}
		return ""
	}
	commit := strings.ToLower(pick(sourceCommitKeys...))
	repo := pick(sourceRepositoryKeys...)
	if !commitShape.MatchString(commit) || repo == "" {
		return nil
	}
	return &SourceRef{Repository: strings.TrimSuffix(repo, ".git"), Commit: commit}
}

// Ran reports whether one of the trace's spans names the code. The token
// that reads repositories sees more of them than most people may, so only
// code a workspace ran is shown to those who can open the workspace.
func (detail *TraceDetail) Ran(code SourceRef) bool {
	want := SourceOf(map[string]string{sourceRepositoryKeys[0]: code.Repository, sourceCommitKeys[0]: code.Commit})
	if detail == nil || want == nil {
		return false
	}
	for _, sp := range detail.Spans {
		if ref := SourceOf(sp.Resource); ref != nil && ref.Repository == want.Repository && ref.Commit == want.Commit {
			return true
		}
	}
	return false
}

// ErrSourceRepository is a repository on a host that is not allowed, or not
// a git/Azure DevOps Git URL.
var ErrSourceRepository = errors.New("artemis: repository not allowed")

// tfsRepo splits https://host/<collection path>/<project>/_git/<repo> into the
// project's API base and the repository name.
func tfsRepo(repository string, hosts []string) (base, repo string, err error) {
	u, err := url.Parse(repository)
	if err != nil || u.Scheme != "https" || u.User != nil || u.RawQuery != "" {
		return "", "", ErrSourceRepository
	}
	// The whole host, port included: the token is sent there. A host on
	// another port than 443 is listed with it.
	host := ""
	for _, h := range hosts {
		if strings.EqualFold(strings.TrimSuffix(u.Host, ":443"), strings.TrimSuffix(h, ":443")) {
			host = h
		}
	}
	if host == "" {
		return "", "", ErrSourceRepository
	}
	before, name, found := strings.Cut(u.EscapedPath(), "/_git/")
	if !found || name == "" || strings.Contains(name, "/") || before == "" {
		return "", "", ErrSourceRepository
	}
	repo, err = url.PathUnescape(name)
	if err != nil || dotSegment(before) || dotSegment(repo) {
		return "", "", ErrSourceRepository
	}
	return "https://" + host + before, repo, nil
}

// dotSegment reports a "." or ".." segment, escaped or not, which would leave
// the project the address names.
func dotSegment(p string) bool {
	plain, err := url.PathUnescape(p)
	if err != nil {
		return true
	}
	for _, segment := range strings.FieldsFunc(plain, func(c rune) bool { return c == '/' || c == '\\' }) {
		if segment == "." || segment == ".." {
			return true
		}
	}
	return false
}

// SourceLink is the page of path at commit, line highlighted.
func SourceLink(repository, commit, file string, line int) string {
	q := url.Values{}
	q.Set("path", "/"+strings.TrimPrefix(file, "/"))
	q.Set("version", "GC"+commit)
	if line > 0 {
		q.Set("line", fmt.Sprint(line))
		q.Set("lineEnd", fmt.Sprint(line))
		q.Set("lineStartColumn", "1")
		q.Set("lineEndColumn", "1")
	}
	q.Set("_a", "contents")
	return repository + "?" + q.Encode()
}

var containerPrefixes = []string{"/usr/src/app/", "/opt/app/", "/app/", "/src/", "/workspace/", "/home/app/", "/var/www/", "/code/"}

// SourceSuffixes are the path endings a frame's file may have in the
// repository, most specific first. A Java or .NET frame names only the file;
// its package (from the function) gives the directories.
func SourceSuffixes(file, fn string) []string {
	file = strings.TrimSpace(strings.ReplaceAll(file, `\`, "/"))
	file = strings.TrimPrefix(strings.TrimPrefix(file, "file://"), "webpack:///")
	if i := strings.Index(file, "?"); i >= 0 {
		file = file[:i]
	}
	if file == "" {
		return nil
	}
	var out []string
	add := func(s string) {
		s = strings.TrimPrefix(path.Clean("/"+s), "/")
		if s != "" && s != "." {
			for _, o := range out {
				if o == s {
					return
				}
			}
			out = append(out, s)
		}
	}
	if !strings.Contains(file, "/") && fn != "" {
		// com.example.orders.OrderService.place → com/example/orders/OrderService.java
		parts := strings.Split(strings.Split(fn, "(")[0], ".")
		if len(parts) > 2 {
			pkg := parts[:len(parts)-2]
			for i := 0; i < len(pkg); i++ {
				add(strings.Join(pkg[i:], "/") + "/" + file)
			}
		}
		add(file)
		return out
	}
	for _, p := range containerPrefixes {
		if strings.HasPrefix(file, p) {
			add(strings.TrimPrefix(file, p))
		}
	}
	segments := strings.Split(strings.Trim(file, "/"), "/")
	for i := range segments {
		add(strings.Join(segments[i:], "/"))
	}
	return out
}

// SourceAnswer is a frame's place in the repository.
type SourceAnswer struct {
	Path string `json:"path"`
	URL  string `json:"url"`
	// Exact: the path was found in the repository's tree at that commit.
	// Otherwise it is the most likely guess and the link may 404.
	Exact bool `json:"exact"`
	// Start is the line number of Lines[0]; Lines is empty without a token.
	Start int      `json:"start,omitempty"`
	Lines []string `json:"lines,omitempty"`
	// Reason says why there is no code shown, when there is none.
	Reason string `json:"reason,omitempty"`
}

// SourceReader reads repositories with a read-only token.
type SourceReader struct {
	hosts  []string
	token  func() string
	client *http.Client

	mu    sync.Mutex
	trees map[string]sourceTree
	files map[string][]string
}

type sourceTree struct {
	paths []string
	at    time.Time
}

const (
	sourceContext  = 5
	sourceMaxTrees = 16
	sourceMaxFiles = 256
	sourceMaxFile  = 2 << 20
	sourceMaxTree  = 32 << 20
)

// NewSourceReader reads repositories on hosts; token is read on each call
// ("" means links only).
func NewSourceReader(hosts []string, token func() string) *SourceReader {
	client := &http.Client{Timeout: 15 * time.Second, CheckRedirect: sameHostOnly}
	return &SourceReader{hosts: hosts, token: token, client: client,
		trees: map[string]sourceTree{}, files: map[string][]string{}}
}

// sameHostOnly refuses a redirect off the host that was allowed.
func sameHostOnly(req *http.Request, via []*http.Request) error {
	if len(via) >= 5 || req.URL.Scheme != "https" || !strings.EqualFold(req.URL.Host, via[0].URL.Host) {
		return errors.New("source: redirect refused")
	}
	return nil
}

// WithClient replaces the HTTP client (tests).
func (r *SourceReader) WithClient(c *http.Client) *SourceReader { r.client = c; return r }

// Resolve places a frame of ref in its repository.
func (r *SourceReader) Resolve(ctx context.Context, ref SourceRef, file, fn string, line int) (SourceAnswer, error) {
	ref.Commit = strings.ToLower(strings.TrimSpace(ref.Commit))
	if !commitShape.MatchString(ref.Commit) {
		return SourceAnswer{}, ErrSourceRepository
	}
	base, repo, err := tfsRepo(ref.Repository, r.hosts)
	if err != nil {
		return SourceAnswer{}, err
	}
	suffixes := SourceSuffixes(file, fn)
	if len(suffixes) == 0 {
		return SourceAnswer{}, ErrSourceRepository
	}
	guess := SourceAnswer{Path: suffixes[0], URL: SourceLink(ref.Repository, ref.Commit, suffixes[0], line)}
	token := ""
	if r.token != nil {
		token = strings.TrimSpace(r.token())
	}
	if token == "" {
		guess.Reason = "No repository token is set, so the code is not shown and the path is a guess."
		return guess, nil
	}
	paths, err := r.tree(ctx, base, repo, ref.Commit, token)
	if err != nil {
		guess.Reason = "The repository could not be read at this commit."
		return guess, nil
	}
	found := matchSuffix(paths, suffixes)
	if found == "" {
		guess.Reason = "No file in the repository at this commit matches this frame."
		return guess, nil
	}
	out := SourceAnswer{Path: found, URL: SourceLink(ref.Repository, ref.Commit, found, line), Exact: true}
	if line <= 0 {
		return out, nil
	}
	lines, err := r.file(ctx, base, repo, ref.Commit, found, token)
	if err != nil {
		out.Reason = "The file could not be read."
		return out, nil
	}
	if line > len(lines) {
		out.Reason = "The line is past the end of the file at this commit."
		return out, nil
	}
	from := max(1, line-sourceContext)
	to := min(len(lines), line+sourceContext)
	out.Start, out.Lines = from, lines[from-1:to]
	return out, nil
}

// matchSuffix is the repository path that ends with the most specific
// suffix; among several, the shortest (a test copy is usually deeper).
func matchSuffix(paths, suffixes []string) string {
	for _, s := range suffixes {
		var hits []string
		for _, p := range paths {
			if p == s || strings.HasSuffix(p, "/"+s) {
				hits = append(hits, p)
			}
		}
		if len(hits) > 0 {
			sort.Slice(hits, func(i, j int) bool {
				ti, tj := strings.Contains(hits[i], "/test"), strings.Contains(hits[j], "/test")
				if ti != tj {
					return !ti
				}
				return len(hits[i]) < len(hits[j])
			})
			return hits[0]
		}
	}
	return ""
}

func (r *SourceReader) get(ctx context.Context, endpoint, token string, limit int64) ([]byte, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, endpoint, nil)
	if err != nil {
		return nil, err
	}
	req.SetBasicAuth("", token)
	req.Header.Set("Accept", "application/json")
	resp, err := r.client.Do(req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("source: status %d", resp.StatusCode)
	}
	body, err := io.ReadAll(io.LimitReader(resp.Body, limit+1))
	if err != nil {
		return nil, err
	}
	if int64(len(body)) > limit {
		return nil, errors.New("source: answer too large")
	}
	return body, nil
}

func itemsURL(base, repo string, q url.Values, commit string) string {
	q.Set("versionDescriptor.versionType", "commit")
	q.Set("versionDescriptor.version", commit)
	q.Set("api-version", "4.1")
	return base + "/_apis/git/repositories/" + url.PathEscape(repo) + "/items?" + q.Encode()
}

func (r *SourceReader) tree(ctx context.Context, base, repo, commit, token string) ([]string, error) {
	key := base + "|" + repo + "|" + commit
	r.mu.Lock()
	if t, ok := r.trees[key]; ok {
		r.mu.Unlock()
		return t.paths, nil
	}
	r.mu.Unlock()
	body, err := r.get(ctx, itemsURL(base, repo, url.Values{"recursionLevel": {"Full"}, "scopePath": {"/"}}, commit), token, sourceMaxTree)
	if err != nil {
		return nil, err
	}
	var listing struct {
		Value []struct {
			Path     string `json:"path"`
			IsFolder bool   `json:"isFolder"`
		} `json:"value"`
	}
	if err := json.Unmarshal(body, &listing); err != nil {
		return nil, err
	}
	paths := make([]string, 0, len(listing.Value))
	for _, item := range listing.Value {
		if !item.IsFolder {
			paths = append(paths, strings.TrimPrefix(item.Path, "/"))
		}
	}
	r.mu.Lock()
	if len(r.trees) >= sourceMaxTrees {
		oldest := ""
		for k, t := range r.trees {
			if oldest == "" || t.at.Before(r.trees[oldest].at) {
				oldest = k
			}
		}
		delete(r.trees, oldest)
	}
	r.trees[key] = sourceTree{paths: paths, at: time.Now()}
	r.mu.Unlock()
	return paths, nil
}

func (r *SourceReader) file(ctx context.Context, base, repo, commit, file, token string) ([]string, error) {
	key := base + "|" + repo + "|" + commit + "|" + file
	r.mu.Lock()
	if lines, ok := r.files[key]; ok {
		r.mu.Unlock()
		return lines, nil
	}
	r.mu.Unlock()
	body, err := r.get(ctx, itemsURL(base, repo, url.Values{"path": {"/" + file}, "includeContent": {"true"}}, commit), token, sourceMaxFile*2)
	if err != nil {
		return nil, err
	}
	var item struct {
		Content string `json:"content"`
	}
	if err := json.Unmarshal(body, &item); err != nil {
		return nil, err
	}
	lines := strings.Split(strings.ReplaceAll(item.Content, "\r\n", "\n"), "\n")
	r.mu.Lock()
	if len(r.files) >= sourceMaxFiles {
		for k := range r.files {
			delete(r.files, k)
			break
		}
	}
	r.files[key] = lines
	r.mu.Unlock()
	return lines, nil
}
