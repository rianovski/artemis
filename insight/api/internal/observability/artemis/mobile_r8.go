package artemis

import (
	"archive/zip"
	"bufio"
	"compress/gzip"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"time"
)

// Android release builds are minified by R8, so a crash's stack names classes
// like a.b.c. The app's pipeline publishes R8's mapping.txt as build artifact
// "artemis-r8-mapping", the app sends that build's id as app.build, and this
// file fetches the mapping from git (with the PAT core-api already holds) and
// turns obfuscated frames back into class, method, file and line. A mapping is
// never held in memory whole: it is kept gzipped on local disk and scanned for
// the few classes a stack names; results are cached per stack.
const (
	r8ArtifactName   = "artemis-r8-mapping"
	r8MaxZipBytes    = 512 << 20
	r8MaxCached      = 2000
	r8FailureBackoff = 10 * time.Minute
)

var (
	r8FramePattern = regexp.MustCompile(`at ([A-Za-z_$][\w$]*(?:\.[A-Za-z_$][\w$]*)*)\.([\w$<>-]+)\(([^:)]*)(?::(\d+))?\)`)
	r8ClassToken   = regexp.MustCompile(`^(?:Caused by: |Suppressed: )?([A-Za-z_$][\w$]*(?:\.[A-Za-z_$][\w$]*)+)(:|$)`)
	r8BuildPattern = regexp.MustCompile(`^[0-9]{1,12}$`)
)

// MobileMappings gives the R8 mapping of one build of an app, as a gzipped
// file on disk, or ErrMappingPending while it is still being fetched.
type MobileMappings interface {
	MappingFile(ctx context.Context, app, build string) (string, error)
}

var (
	ErrMappingPending = errors.New("artemis: mapping is being fetched")
	ErrNoMapping      = errors.New("artemis: no mapping for this build")
)

// WithMobileMappings turns on deobfuscation of mobile stack traces.
func (s *Service) WithMobileMappings(m MobileMappings) *Service {
	s.r8 = m
	s.r8Cache = map[string]string{}
	return s
}

// TFSMappings reads mappings from the build artifacts of the app's pipeline.
type TFSMappings struct {
	base     string            // https://tfs.example/tfs
	projects map[string]string // app -> "Collection/Project" (environment overrides)
	lookup   func(ctx context.Context, app string) string
	token    func() string
	client   *http.Client
	dir      string
	uploads  string // uploaded debug files (mobile_symbol_uploads.go); "" = none

	mu       sync.Mutex
	fetching map[string]bool
	failed   map[string]time.Time
}

// NewTFSMappings parses projects as "app=Collection/Project,app2=...".
func NewTFSMappings(base, projects string, token func() string, client *http.Client) *TFSMappings {
	m := &TFSMappings{base: strings.TrimRight(base, "/"), projects: map[string]string{}, token: token, client: client,
		dir: filepath.Join(os.TempDir(), "artemis-r8"), fetching: map[string]bool{}, failed: map[string]time.Time{}}
	for _, pair := range strings.Split(projects, ",") {
		app, project, ok := strings.Cut(strings.TrimSpace(pair), "=")
		parts := strings.Split(project, "/")
		if ok && app != "" && len(parts) == 2 && parts[0] != "" && parts[1] != "" {
			m.projects[app] = project
		}
	}
	return m
}

// WithProjectLookup reads an app's pipeline project from its settings when
// the environment names none.
func (m *TFSMappings) WithProjectLookup(lookup func(ctx context.Context, app string) string) *TFSMappings {
	m.lookup = lookup
	return m
}

func (m *TFSMappings) MappingFile(ctx context.Context, app, build string) (string, error) {
	if p := m.uploaded(app, build, "mapping.txt.gz"); p != "" {
		return p, nil
	}
	return m.ensure(ctx, app, build, "mapping", func(key string) string {
		return filepath.Join(m.dir, key+".txt.gz")
	}, m.download)
}

// ensure returns target once a build's artifact is on disk; until then it
// fetches it once in the background (ErrMappingPending), and after a failure
// answers ErrNoMapping for r8FailureBackoff.
func (m *TFSMappings) ensure(ctx context.Context, app, build, kind string, target func(key string) string, fetch func(ctx context.Context, project, build, target string) error) (string, error) {
	project, ok := m.projects[app]
	if !ok && m.lookup != nil {
		project = m.lookup(ctx, app)
		ok = project != ""
	}
	if !ok || !r8BuildPattern.MatchString(build) || m.base == "" {
		return "", ErrNoMapping
	}
	name := target(fmt.Sprintf("%x-%s", sha256.Sum256([]byte(app+"/"+project)), build))
	if _, err := os.Stat(name); err == nil {
		return name, nil
	}
	id := kind + "/" + app + "/" + build
	m.mu.Lock()
	defer m.mu.Unlock()
	if at, bad := m.failed[id]; bad && time.Since(at) < r8FailureBackoff {
		return "", ErrNoMapping
	}
	if !m.fetching[id] {
		m.fetching[id] = true
		go m.fetch(id, func(ctx context.Context) error { return fetch(ctx, project, build, name) })
	}
	return "", ErrMappingPending
}

func (m *TFSMappings) fetch(id string, run func(ctx context.Context) error) {
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Minute)
	defer cancel()
	err := run(ctx)
	m.mu.Lock()
	defer m.mu.Unlock()
	delete(m.fetching, id)
	if err != nil {
		m.failed[id] = time.Now()
	}
}

func (m *TFSMappings) get(ctx context.Context, u string) (*http.Response, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, u, nil)
	if err != nil {
		return nil, err
	}
	req.SetBasicAuth("", m.token())
	resp, err := m.client.Do(req)
	if err != nil {
		return nil, err
	}
	if resp.StatusCode != http.StatusOK {
		resp.Body.Close()
		return nil, fmt.Errorf("artemis: git answered %d", resp.StatusCode)
	}
	return resp, nil
}

func (m *TFSMappings) download(ctx context.Context, project, build, name string) error {
	return m.downloadArtifact(ctx, project, build, r8ArtifactName, func(zr *zip.Reader) error {
		for _, f := range zr.File {
			if filepath.Base(f.Name) != "mapping.txt" {
				continue
			}
			in, err := f.Open()
			if err != nil {
				return err
			}
			defer in.Close()
			if err := os.MkdirAll(m.dir, 0o700); err != nil {
				return err
			}
			out, err := os.CreateTemp(m.dir, "partial-*")
			if err != nil {
				return err
			}
			gz := gzip.NewWriter(out)
			_, copyErr := io.Copy(gz, io.LimitReader(in, 4*r8MaxZipBytes))
			closeErr := gz.Close()
			out.Close()
			if copyErr != nil || closeErr != nil {
				os.Remove(out.Name())
				return errors.Join(copyErr, closeErr)
			}
			return os.Rename(out.Name(), name)
		}
		return errors.New("artemis: artifact has no mapping.txt")
	})
}

// downloadArtifact fetches one build artifact of the app's pipeline as a zip
// (at most r8MaxZipBytes, only from the same git) and hands it to take.
func (m *TFSMappings) downloadArtifact(ctx context.Context, project, build, artifactName string, take func(*zip.Reader) error) error {
	meta := fmt.Sprintf("%s/%s/_apis/build/builds/%s/artifacts?artifactName=%s&api-version=5.1", m.base, project, build, url.QueryEscape(artifactName))
	resp, err := m.get(ctx, meta)
	if err != nil {
		return err
	}
	var artifact struct {
		Resource struct {
			DownloadURL string `json:"downloadUrl"`
		} `json:"resource"`
	}
	err = json.NewDecoder(io.LimitReader(resp.Body, 1<<20)).Decode(&artifact)
	resp.Body.Close()
	if err != nil {
		return err
	}
	// Only follow a download link on the same git.
	link, err := url.Parse(artifact.Resource.DownloadURL)
	base, _ := url.Parse(m.base)
	if err != nil || base == nil || link.Host != base.Host || link.Scheme != base.Scheme {
		return errors.New("artemis: unexpected artifact link")
	}
	resp, err = m.get(ctx, link.String())
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	tmp, err := os.CreateTemp(os.TempDir(), "artemis-artifact-*.zip")
	if err != nil {
		return err
	}
	defer os.Remove(tmp.Name())
	defer tmp.Close()
	n, err := io.Copy(tmp, io.LimitReader(resp.Body, r8MaxZipBytes+1))
	if err != nil {
		return err
	}
	if n > r8MaxZipBytes {
		return errors.New("artemis: build artifact too large")
	}
	zr, err := zip.NewReader(tmp, n)
	if err != nil {
		return err
	}
	return take(zr)
}

// --- Retracing ---

type r8Member struct {
	start, end       int // obfuscated line range, 0 when absent
	origStart        int
	origEnd          int
	name, returnType string
	class            string // set when an inlined method came from another class
}

type r8Class struct {
	name    string
	file    string
	members map[string][]r8Member
}

// readMapping scans a gzipped mapping.txt for the given obfuscated classes.
func readMapping(path string, want map[string]bool) (map[string]*r8Class, error) {
	f, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	defer f.Close()
	zr, err := gzip.NewReader(f)
	if err != nil {
		return nil, err
	}
	defer zr.Close()
	return parseMapping(zr, want)
}

func parseMapping(r io.Reader, want map[string]bool) (map[string]*r8Class, error) {
	out := map[string]*r8Class{}
	var current *r8Class
	sc := bufio.NewScanner(r)
	sc.Buffer(make([]byte, 64<<10), 4<<20)
	for sc.Scan() {
		line := sc.Text()
		if line == "" {
			continue
		}
		if line[0] != ' ' && line[0] != '#' {
			current = nil
			original, obfuscated, ok := strings.Cut(strings.TrimSuffix(line, ":"), " -> ")
			if ok && want[obfuscated] {
				current = &r8Class{name: original, members: map[string][]r8Member{}}
				out[obfuscated] = current
			}
			continue
		}
		if current == nil {
			continue
		}
		trimmed := strings.TrimSpace(line)
		if strings.HasPrefix(trimmed, "#") {
			var meta struct {
				ID       string `json:"id"`
				FileName string `json:"fileName"`
			}
			if json.Unmarshal([]byte(strings.TrimSpace(trimmed[1:])), &meta) == nil && meta.ID == "sourceFile" {
				current.file = meta.FileName
			}
			continue
		}
		if m, obf, ok := parseMember(trimmed); ok {
			current.members[obf] = append(current.members[obf], m)
		}
	}
	return out, sc.Err()
}

// parseMember reads "1:5:void run(int):10:14 -> a" (fields have no "(").
func parseMember(s string) (r8Member, string, bool) {
	left, obf, ok := strings.Cut(s, " -> ")
	if !ok || !strings.Contains(left, "(") {
		return r8Member{}, "", false
	}
	var m r8Member
	// Leading obfuscated line range.
	if a, rest, ok := strings.Cut(left, ":"); ok && isDigits(a) {
		if b, rest2, ok := strings.Cut(rest, ":"); ok && isDigits(b) {
			m.start, _ = strconv.Atoi(a)
			m.end, _ = strconv.Atoi(b)
			left = rest2
		}
	}
	// Trailing original line range after the closing parenthesis.
	close := strings.LastIndexByte(left, ')')
	if close < 0 {
		return r8Member{}, "", false
	}
	if tail := left[close+1:]; strings.HasPrefix(tail, ":") {
		parts := strings.Split(tail[1:], ":")
		m.origStart, _ = strconv.Atoi(parts[0])
		if len(parts) > 1 {
			m.origEnd, _ = strconv.Atoi(parts[1])
		}
	}
	sig := left[:close+1]
	returnType, rest, ok := strings.Cut(sig, " ")
	if !ok {
		return r8Member{}, "", false
	}
	name := rest[:strings.IndexByte(rest, '(')]
	if i := strings.LastIndexByte(name, '.'); i >= 0 {
		m.class, name = name[:i], name[i+1:]
	}
	m.name, m.returnType = name, returnType
	return m, obf, true
}

func isDigits(s string) bool {
	if s == "" {
		return false
	}
	for _, c := range s {
		if c < '0' || c > '9' {
			return false
		}
	}
	return true
}

// retraceStack rewrites a stack trace with what classes names.
func retraceStack(stack string, classes map[string]*r8Class) string {
	var b strings.Builder
	for i, line := range strings.Split(stack, "\n") {
		if i > 0 {
			b.WriteByte('\n')
		}
		b.WriteString(retraceLine(line, classes))
	}
	return b.String()
}

func retraceLine(line string, classes map[string]*r8Class) string {
	indent := line[:len(line)-len(strings.TrimLeft(line, " \t"))]
	body := strings.TrimLeft(line, " \t")
	if m := r8FramePattern.FindStringSubmatchIndex(body); m != nil && m[0] == 0 {
		class, method := body[m[2]:m[3]], body[m[4]:m[5]]
		c := classes[class]
		if c == nil {
			return line
		}
		lineNo := 0
		if m[8] >= 0 {
			lineNo, _ = strconv.Atoi(body[m[8]:m[9]])
		}
		file := c.file
		if file == "" {
			file = body[m[6]:m[7]]
		}
		frames := r8Frames(c, method, lineNo)
		if len(frames) == 0 {
			return fmt.Sprintf("%sat %s.%s(%s%s)%s", indent, c.name, method, file, lineSuffix(lineNo), body[m[1]:])
		}
		parts := make([]string, 0, len(frames))
		for _, f := range frames {
			owner, ownerFile := c.name, file
			if f.class != "" {
				owner, ownerFile = f.class, simpleFile(f.class)
			}
			parts = append(parts, fmt.Sprintf("%sat %s.%s(%s%s)", indent, owner, f.name, ownerFile, lineSuffix(f.line)))
		}
		return strings.Join(parts, "\n") + body[m[1]:]
	}
	if m := r8ClassToken.FindStringSubmatchIndex(body); m != nil {
		if c := classes[body[m[2]:m[3]]]; c != nil {
			return indent + body[:m[2]] + c.name + body[m[3]:]
		}
	}
	return line
}

type r8Frame struct {
	name, class string
	line        int
}

// r8Frames resolves one obfuscated method at a line; several frames mean R8
// inlined them, innermost first, as the mapping lists them.
func r8Frames(c *r8Class, method string, line int) []r8Frame {
	members := c.members[method]
	out := []r8Frame{}
	for _, m := range members {
		if line > 0 && m.start > 0 && (line < m.start || line > m.end) {
			continue
		}
		orig := m.origStart
		switch {
		case m.origStart > 0 && m.origEnd > m.origStart && line >= m.start:
			orig = m.origStart + (line - m.start)
		case m.origStart == 0 && m.start > 0:
			orig = line
		}
		out = append(out, r8Frame{name: m.name, class: m.class, line: orig})
	}
	// Without a line, overloads that share an obfuscated name are ambiguous:
	// show one name only when every candidate agrees.
	if line == 0 && len(out) > 1 {
		for _, f := range out[1:] {
			if f.name != out[0].name || f.class != out[0].class {
				return nil
			}
		}
		return out[:1]
	}
	return out
}

func lineSuffix(line int) string {
	if line <= 0 {
		return ""
	}
	return ":" + strconv.Itoa(line)
}

func simpleFile(class string) string {
	name := class[strings.LastIndexByte(class, '.')+1:]
	if i := strings.IndexByte(name, '$'); i >= 0 {
		name = name[:i]
	}
	return name + ".java"
}

// classesIn are the obfuscated class names a stack (or a type) mentions.
func classesIn(texts ...string) map[string]bool {
	out := map[string]bool{}
	for _, text := range texts {
		for _, line := range strings.Split(text, "\n") {
			body := strings.TrimLeft(line, " \t")
			if m := r8FramePattern.FindStringSubmatch(body); m != nil {
				out[m[1]] = true
			} else if m := r8ClassToken.FindStringSubmatch(body); m != nil {
				out[m[1]] = true
			}
		}
	}
	return out
}

// Deobfuscation state on the page: "", "done", "pending" or "missing".
const (
	R8Done    = "done"
	R8Pending = "pending"
	R8Missing = "missing"
)

// retrace deobfuscates a stack and an exception type of one build.
func (s *Service) retrace(ctx context.Context, app, build, exceptionType, stack string) (string, string, string) {
	if s.r8 == nil || (build == "" && !appleStack(stack)) || (stack == "" && exceptionType == "") {
		return exceptionType, stack, ""
	}
	sum := sha256.Sum256([]byte(app + "\x00" + build + "\x00" + exceptionType + "\x00" + stack))
	key := hex.EncodeToString(sum[:])
	s.r8Mu.Lock()
	cached, ok := s.r8Cache[key]
	s.r8Mu.Unlock()
	if ok {
		typ, rest, _ := strings.Cut(cached, "\x00")
		return typ, rest, R8Done
	}
	if appleStack(stack) {
		out, state := s.symbolicateBuild(ctx, app, build, stack)
		if state == R8Done {
			s.r8Mu.Lock()
			if len(s.r8Cache) >= r8MaxCached {
				s.r8Cache = map[string]string{}
			}
			s.r8Cache[key] = exceptionType + "\x00" + out
			s.r8Mu.Unlock()
		}
		return exceptionType, out, state
	}
	path, err := s.r8.MappingFile(ctx, app, build)
	switch {
	case errors.Is(err, ErrMappingPending):
		return exceptionType, stack, R8Pending
	case err != nil:
		return exceptionType, stack, R8Missing
	}
	classes, err := readMapping(path, classesIn(exceptionType, stack))
	if err != nil {
		return exceptionType, stack, R8Missing
	}
	typ := exceptionType
	if c := classes[exceptionType]; c != nil {
		typ = c.name
	}
	out := retraceStack(stack, classes)
	s.r8Mu.Lock()
	if len(s.r8Cache) >= r8MaxCached {
		s.r8Cache = map[string]string{}
	}
	s.r8Cache[key] = typ + "\x00" + out
	s.r8Mu.Unlock()
	return typ, out, R8Done
}
