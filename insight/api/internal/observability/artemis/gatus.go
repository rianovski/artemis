package artemis

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"time"
)

// Phase 17.1: uptime checks run on Gatus. The managed Gatus (one per site,
// namespace artemis-synthetics) is scraped by the hub's vmagent into the
// probe_* series the page already reads; what metrics cannot carry (which
// condition failed, the error) is read here from its endpoint statuses API.
// A Gatus another team runs (17.1c) is only read here, never scraped.

// GatusSource is one Gatus core-api reads: a site of the managed one
// (Location set) or a team's own (ID set).
type GatusSource struct {
	ID        int64     `json:"id,omitempty"`
	Name      string    `json:"name"`
	URL       string    `json:"url"`
	Location  string    `json:"location,omitempty"`
	Cluster   string    `json:"cluster,omitempty"`
	Project   string    `json:"project,omitempty"`
	Groups    []string  `json:"groups"`
	HasToken  bool      `json:"has_token"`
	CreatedBy string    `json:"created_by,omitempty"`
	CreatedAt time.Time `json:"created_at"`
	token     string
}

type gatusCondition struct {
	Condition string `json:"condition"`
	Success   bool   `json:"success"`
}

type gatusResult struct {
	Status     int              `json:"status"`
	Hostname   string           `json:"hostname"`
	Duration   int64            `json:"duration"` // nanoseconds
	Errors     []string         `json:"errors"`
	Conditions []gatusCondition `json:"conditionResults"`
	Success    bool             `json:"success"`
	Timestamp  time.Time        `json:"timestamp"`
}

type gatusEndpoint struct {
	Name    string        `json:"name"`
	Group   string        `json:"group"`
	Key     string        `json:"key"`
	Results []gatusResult `json:"results"`
}

// last is the newest result (Gatus lists them oldest first).
func (e gatusEndpoint) last() *gatusResult {
	if len(e.Results) == 0 {
		return nil
	}
	return &e.Results[len(e.Results)-1]
}

const (
	gatusCacheFor  = time.Minute
	gatusMaxBody   = 32 << 20
	gatusMaxChecks = 2000
)

// GatusReader reads Gatus endpoint statuses, each answer kept a minute.
type GatusReader struct {
	client   *http.Client
	managed  []GatusSource
	external func(ctx context.Context) ([]GatusSource, error)

	mu    sync.Mutex
	cache map[string]gatusCached
}

type gatusCached struct {
	at        time.Time
	endpoints []gatusEndpoint
	err       error
}

// DefaultManagedGatus is where the managed Gatus answers inside the hub
// cluster (chart artemis-gatus).
const DefaultManagedGatus = "pdc=http://gatus-pdc.artemis-synthetics.svc.cluster.local:8080,drc=http://gatus-drc.artemis-synthetics.svc.cluster.local:8080"

// NewGatusReader reads the managed Gatus sites from list ("<location>=<url>,…",
// ARTEMIS_GATUS_URLS; "-" for none) and the teams' Gatus from external.
func NewGatusReader(list string, external func(ctx context.Context) ([]GatusSource, error)) *GatusReader {
	list = strings.TrimSpace(list)
	if list == "" {
		list = DefaultManagedGatus
	}
	g := &GatusReader{
		client: &http.Client{
			Timeout:   10 * time.Second,
			Transport: &http.Transport{Proxy: http.ProxyFromEnvironment, MaxIdleConnsPerHost: 2},
			// A redirect could lead past the allow-list the URL passed.
			CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse },
		},
		external: external,
		cache:    map[string]gatusCached{},
	}
	for _, part := range strings.Split(list, ",") {
		location, address, ok := strings.Cut(strings.TrimSpace(part), "=")
		if ok && location != "" && strings.HasPrefix(address, "http") {
			g.managed = append(g.managed, GatusSource{Name: "managed-" + location, Location: location, URL: strings.TrimRight(address, "/")})
		}
	}
	return g
}

// statuses is a source's endpoints with up to results results each.
func (g *GatusReader) statuses(ctx context.Context, src GatusSource, results int) ([]gatusEndpoint, error) {
	key := src.URL + "|" + strconv.Itoa(results)
	g.mu.Lock()
	cached, ok := g.cache[key]
	g.mu.Unlock()
	if ok && time.Since(cached.at) < gatusCacheFor {
		return cached.endpoints, cached.err
	}
	endpoints, err := g.fetch(ctx, src, results)
	g.mu.Lock()
	g.cache[key] = gatusCached{at: time.Now(), endpoints: endpoints, err: err}
	g.mu.Unlock()
	return endpoints, err
}

func (g *GatusReader) fetch(ctx context.Context, src GatusSource, results int) ([]gatusEndpoint, error) {
	request, err := http.NewRequestWithContext(ctx, http.MethodGet,
		fmt.Sprintf("%s/api/v1/endpoints/statuses?page=1&pageSize=%d", src.URL, results), nil)
	if err != nil {
		return nil, err
	}
	request.Header.Set("Accept", "application/json")
	if src.token != "" {
		request.Header.Set("Authorization", "Bearer "+src.token)
	}
	response, err := g.client.Do(request)
	if err != nil {
		return nil, errors.New("gatus " + src.Name + " unreachable")
	}
	defer response.Body.Close()
	if response.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("gatus %s answered %d", src.Name, response.StatusCode)
	}
	var endpoints []gatusEndpoint
	if err := json.NewDecoder(io.LimitReader(response.Body, gatusMaxBody)).Decode(&endpoints); err != nil {
		return nil, fmt.Errorf("gatus %s: unreadable statuses", src.Name)
	}
	if len(endpoints) > gatusMaxChecks {
		endpoints = endpoints[:gatusMaxChecks]
	}
	return endpoints, nil
}

// Probe is how a Gatus name reads on the page: "<check> | <target>" is split
// as vmagent splits it, else the whole name is the check.
func gatusProbe(name string) (probe, target string) {
	if check, target, ok := strings.Cut(name, " | "); ok && check != "" {
		return check, target
	}
	return name, ""
}

// gatusGroup is the managed Gatus group of a workspace.
func gatusGroup(w Workspace) string {
	if w.Project == "" {
		return w.Cluster
	}
	return w.Cluster + "/" + w.Project
}

// ProbeFailure is why a check failed at one location: the conditions that
// did not hold, as Gatus writes them ("[STATUS] (503) < 400"), and its errors.
type ProbeFailure struct {
	Location   string    `json:"location,omitempty"`
	Conditions []string  `json:"conditions"`
	Errors     []string  `json:"errors"`
	At         time.Time `json:"at"`
}

func failureOf(location string, r *gatusResult) *ProbeFailure {
	if r == nil || r.Success {
		return nil
	}
	f := &ProbeFailure{Location: location, Conditions: []string{}, Errors: []string{}, At: r.Timestamp}
	for _, c := range r.Conditions {
		if !c.Success {
			f.Conditions = append(f.Conditions, clip(c.Condition, 300))
		}
	}
	for _, e := range r.Errors {
		if len(f.Errors) < 3 {
			f.Errors = append(f.Errors, clip(e, 300))
		}
	}
	return f
}

// managedFailures is, per probe name of w's group, why it fails where it
// fails. A site that cannot be read adds nothing.
func (g *GatusReader) managedFailures(ctx context.Context, w Workspace) map[string][]ProbeFailure {
	out := map[string][]ProbeFailure{}
	// The page waits for this: a site that does not answer costs 4 s at most,
	// once a minute (the error is kept like an answer).
	ctx, cancel := context.WithTimeout(ctx, 4*time.Second)
	defer cancel()
	group := gatusGroup(w)
	for _, src := range g.managed {
		endpoints, err := g.statuses(ctx, src, 1)
		if err != nil {
			continue
		}
		for _, e := range endpoints {
			if e.Group != group {
				continue
			}
			if f := failureOf(src.Location, e.last()); f != nil {
				probe, _ := gatusProbe(e.Name)
				out[probe] = append(out[probe], *f)
			}
		}
	}
	return out
}

// externalRows are the checks of the teams' Gatus registered for w, read
// from their statuses (no metrics: their own Gatus keeps the history).
func (g *GatusReader) externalRows(ctx context.Context, w Workspace) ([]ProbeRow, []string) {
	if g.external == nil {
		return nil, nil
	}
	sources, err := g.external(ctx)
	if err != nil {
		return nil, []string{"Connected Gatus could not be listed"}
	}
	var rows []ProbeRow
	var problems []string
	for _, src := range sources {
		if src.Cluster != w.Cluster || src.Project != w.Project {
			continue
		}
		endpoints, err := g.statuses(ctx, src, 20)
		if err != nil {
			problems = append(problems, err.Error())
			continue
		}
		groups := map[string]bool{}
		for _, group := range src.Groups {
			groups[group] = true
		}
		for _, e := range endpoints {
			if len(groups) > 0 && !groups[e.Group] {
				continue
			}
			if row, ok := externalRow(src, e); ok {
				rows = append(rows, row)
			}
		}
	}
	return rows, problems
}

func externalRow(src GatusSource, e gatusEndpoint) (ProbeRow, bool) {
	last := e.last()
	if last == nil {
		return ProbeRow{}, false
	}
	probe, target := gatusProbe(e.Name)
	if target == "" && last.Hostname != "" {
		target = last.Hostname
	}
	up := last.Success
	passed := 0
	for _, r := range e.Results {
		if r.Success {
			passed++
		}
	}
	uptime := 100 * float64(passed) / float64(len(e.Results))
	duration := float64(last.Duration) / 1e6
	row := ProbeRow{Name: probe, Target: target, Module: "http", Up: &up, UptimePct: &uptime, DurationMs: &duration,
		Source: "external", SourceName: src.Name, Group: e.Group}
	if last.Status > 0 {
		status := float64(last.Status)
		row.HTTPStatus = &status
	}
	if f := failureOf("", last); f != nil {
		row.Failing = []ProbeFailure{*f}
	}
	for _, c := range last.Conditions {
		row.Conditions = append(row.Conditions, clip(c.Condition, 300))
	}
	if draft, ok := importDraft(probe, target, last.Conditions); ok {
		row.Import = &draft
	}
	for _, r := range e.Results {
		if !r.Timestamp.IsZero() {
			row.History = append(row.History, ProbeResult{At: r.Timestamp.UTC(), OK: r.Success, DurationMs: float64(r.Duration) / 1e6})
		}
	}
	return row, true
}

// Gatus writes a condition's result with the value it saw:
// "[RESPONSE_TIME] (231) < 5000". The value is dropped to read the rule.
var (
	gatusSeen     = regexp.MustCompile(`^(\[[A-Z_]+\])\s*\([^)]*\)\s*`)
	gatusStatus   = regexp.MustCompile(`^\[STATUS\]\s*(<|==)\s*(\d{3})$`)
	gatusResponse = regexp.MustCompile(`^\[RESPONSE_TIME\]\s*<\s*(\d+)$`)
	gatusCert     = regexp.MustCompile(`^\[CERTIFICATE_EXPIRATION\]\s*>\s*(\d+)h$`)
)

// importDraft is the managed check an external one becomes on Import, when
// its target and conditions fit what a managed check can say.
func importDraft(name, target string, conditions []gatusCondition) (SyntheticCheck, bool) {
	u, err := url.Parse(target)
	if err != nil || (u.Scheme != "http" && u.Scheme != "https") || u.Host == "" {
		return SyntheticCheck{}, false
	}
	draft := SyntheticCheck{Name: cleanCheckName(name), URL: target, IntervalSeconds: 60, MaxResponseMs: 5000, StatusBelow: 400}
	for _, c := range conditions {
		rule := gatusSeen.ReplaceAllString(strings.TrimSpace(c.Condition), "$1 ")
		switch {
		case gatusStatus.MatchString(rule):
			m := gatusStatus.FindStringSubmatch(rule)
			code, _ := strconv.Atoi(m[2])
			if m[1] == "==" {
				code = (code/100 + 1) * 100
			}
			draft.StatusBelow = code
		case gatusResponse.MatchString(rule):
			draft.MaxResponseMs, _ = strconv.Atoi(gatusResponse.FindStringSubmatch(rule)[1])
		case gatusCert.MatchString(rule):
			hours, _ := strconv.Atoi(gatusCert.FindStringSubmatch(rule)[1])
			draft.CertMinDays = max(hours/24, 1)
		}
	}
	return draft, true
}

// cleanCheckName keeps what a check name may hold.
func cleanCheckName(name string) string {
	var b strings.Builder
	for _, r := range name {
		if b.Len() >= 63 {
			break
		}
		if r < 128 && (r == ' ' || r == '.' || r == '_' || r == '-' || r == '(' || r == ')' ||
			(r >= '0' && r <= '9') || (r >= 'a' && r <= 'z') || (r >= 'A' && r <= 'Z')) {
			b.WriteRune(r)
		}
	}
	return strings.TrimSpace(strings.Join(strings.Fields(b.String()), " "))
}

// --- Targets ---

// TargetPolicy is what a check or a connected Gatus may point at, so a check
// cannot be used to scan the internal network: host names under Allowed
// suffixes only (no IP address), on a web port. A host under Direct is
// reached without the proxy.
type TargetPolicy struct {
	Allowed []string
	Direct  []string
}

// Defaults of ARTEMIS_SYNTHETICS_ALLOWED_HOSTS and _DIRECT_HOSTS.
const (
	DefaultSyntheticsAllowed = ".example.com,.example.net"
	DefaultSyntheticsDirect  = ".example.com"
)

func suffixes(list, fallback string) []string {
	if strings.TrimSpace(list) == "" {
		list = fallback
	}
	var out []string
	for _, s := range strings.Split(list, ",") {
		if s = strings.ToLower(strings.TrimSpace(s)); s != "" {
			out = append(out, s)
		}
	}
	return out
}

// NewTargetPolicy reads the two comma-separated suffix lists.
func NewTargetPolicy(allowed, direct string) TargetPolicy {
	return TargetPolicy{Allowed: suffixes(allowed, DefaultSyntheticsAllowed), Direct: suffixes(direct, DefaultSyntheticsDirect)}
}

func underAny(host string, list []string) bool {
	for _, s := range list {
		if strings.HasPrefix(s, ".") && strings.HasSuffix(host, s) || host == strings.TrimPrefix(s, ".") {
			return true
		}
	}
	return false
}

var (
	ErrInvalidSynthetic = errors.New("invalid check")
	targetHost          = regexp.MustCompile(`^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)+$`)
	targetPath          = regexp.MustCompile(`^[A-Za-z0-9._~/%+:@!$&'()*,;=-]*$`)
	webPorts            = map[string]bool{"": true, "80": true, "443": true, "8080": true, "8443": true}
)

func invalid(format string, args ...any) error {
	return fmt.Errorf("%w: %s", ErrInvalidSynthetic, fmt.Sprintf(format, args...))
}

// Check returns the target cleaned, and whether it goes through the proxy.
func (p TargetPolicy) Check(raw string) (string, bool, error) {
	raw = strings.TrimSpace(raw)
	if strings.ContainsFunc(raw, func(r rune) bool { return r <= ' ' || r == 0x7f }) {
		return "", false, invalid("the URL must not hold spaces")
	}
	if len(raw) > 300 {
		return "", false, invalid("the URL is longer than 300 characters")
	}
	u, err := url.Parse(raw)
	if err != nil || (u.Scheme != "http" && u.Scheme != "https") || u.Opaque != "" {
		return "", false, invalid("the URL must start with http:// or https://")
	}
	if u.User != nil {
		return "", false, invalid("the URL must not carry a user or password")
	}
	host := strings.ToLower(u.Hostname())
	if net.ParseIP(host) != nil || !targetHost.MatchString(host) {
		return "", false, invalid("the target must be a host name, not an address")
	}
	if !underAny(host, p.Allowed) {
		return "", false, invalid("%s is not under an allowed domain (%s)", host, strings.Join(p.Allowed, ", "))
	}
	if !webPorts[u.Port()] {
		return "", false, invalid("only ports 80, 443, 8080 and 8443 are allowed")
	}
	if !targetPath.MatchString(u.EscapedPath()) || !targetPath.MatchString(u.RawQuery) || u.Fragment != "" {
		return "", false, invalid("the path or query holds characters a check cannot use")
	}
	if port := u.Port(); port != "" {
		u.Host = host + ":" + port
	} else {
		u.Host = host
	}
	return u.String(), !underAny(host, p.Direct), nil
}
