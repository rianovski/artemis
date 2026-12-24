package artemis

import (
	"context"
	"errors"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"
)

// ruleLogs answers the log store's reads by function, and keeps the queries.
type ruleLogs struct {
	mu      sync.Mutex
	queries []string
	vector  func(q string, at time.Time) []Sample
	streams func(q string, start, end time.Time) []LogStream
	matrix  func(q string) []Series
	err     error
}

func (f *ruleLogs) record(q string) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.queries = append(f.queries, q)
}

func (f *ruleLogs) LokiVector(_ context.Context, q string, at time.Time) ([]Sample, error) {
	f.record(q)
	if f.err != nil || f.vector == nil {
		return nil, f.err
	}
	return f.vector(q, at), nil
}

func (f *ruleLogs) LokiStreams(_ context.Context, q string, start, end time.Time, _ int) ([]LogStream, error) {
	f.record(q)
	if f.err != nil || f.streams == nil {
		return nil, f.err
	}
	return f.streams(q, start, end), nil
}

func (f *ruleLogs) LokiMatrix(_ context.Context, q string, _, _ time.Time, _ time.Duration) ([]Series, error) {
	f.record(q)
	if f.err != nil || f.matrix == nil {
		return nil, f.err
	}
	return f.matrix(q), nil
}

type ruleMetrics struct {
	queries []string
	answer  func(q string) []Sample
}

func (f *ruleMetrics) Query(_ context.Context, q string, _ time.Time) ([]Sample, error) {
	f.queries = append(f.queries, q)
	if f.answer == nil {
		return nil, nil
	}
	return f.answer(q), nil
}

// ruleSeen is an in-memory siemSeenReader.
type ruleSeen map[string]*siemKnown

func (s ruleSeen) SiemSeen(_ context.Context, _ string, scopes []string) (map[string]*siemKnown, error) {
	out := map[string]*siemKnown{}
	for _, sc := range scopes {
		if k, ok := s[sc]; ok {
			out[sc] = &siemKnown{Since: k.Since, Values: map[string]bool{}}
			for v := range k.Values {
				out[sc].Values[v] = true
			}
		}
	}
	return out, nil
}

func builtin(t *testing.T, id string) *SiemDetectionRule {
	t.Helper()
	r, ok := siemBuiltinRuleOf(id)
	if !ok {
		t.Fatalf("no built-in rule %s", id)
	}
	return &r
}

var ruleNow = time.Date(2026, 12, 15, 10, 0, 0, 0, time.UTC)

func TestSiemBuiltinRulesAreComplete(t *testing.T) {
	seen := map[string]bool{}
	for _, r := range SiemBuiltinRules() {
		if seen[r.ID] || !siemRuleID.MatchString(r.ID) {
			t.Fatalf("rule id %q repeated or malformed", r.ID)
		}
		seen[r.ID] = true
		src, ok := siemSourceOf(r.Source)
		if !ok || r.Title == "" || r.What == "" || r.Why == "" || len(r.Check) == 0 || r.Logic == "" || r.Window <= 0 || r.Threshold < 1 {
			t.Fatalf("rule %s is missing a part: %+v", r.ID, r)
		}
		if _, ok := siemSeverities[r.Severity]; !ok || !r.BuiltIn {
			t.Fatalf("rule %s: severity %q, built in %v", r.ID, r.Severity, r.BuiltIn)
		}
		// Application logs are read only where a workspace asks for it.
		if src.Heavy && r.DefaultOn {
			t.Fatalf("rule %s reads application logs and is on by default", r.ID)
		}
		if r.Kind == siemNewValue && r.valueField == "" && r.valuePattern == nil && r.remote == "" && !siemReadsAzure(r.Source) {
			t.Fatalf("new-value rule %s names no value", r.ID)
		}
		if got := siemRuleOf(r.ID, "low"); got.Title != r.Title {
			t.Fatalf("a signal of %s would not be explained: %+v", r.ID, got)
		}
	}
}

func TestSiemRuleQueriesStayInTheirWorkspace(t *testing.T) {
	custom := SiemDetectionRule{SiemRule: SiemRule{Title: "Payment errors", Severity: "high"}, Source: "app_logs",
		Query: `service:payments "card declined" -env:test`, Window: 10, Threshold: 5}
	if err := custom.Normalize(); err != nil {
		t.Fatal(err)
	}
	q, err := custom.streamQuery(siemScope{Cluster: "dev", Project: "shop"})
	if err != nil {
		t.Fatal(err)
	}
	for _, want := range []string{`cluster="dev"`, `project="shop"`, `service_name=~"payments"`, `env!~"test"`, `|= "card declined"`, `namespace!=""`} {
		if !strings.Contains(q, want) {
			t.Fatalf("query %s lacks %s", q, want)
		}
	}
	// A source without the project label is narrowed to the workspace's namespaces.
	proc := SiemDetectionRule{SiemRule: SiemRule{Title: "Port scanner", Severity: "medium"}, Source: "processes", Query: "nmap", Window: 5, Threshold: 1}
	if err := proc.Normalize(); err != nil {
		t.Fatal(err)
	}
	q, err = proc.streamQuery(siemScope{Cluster: "dev", Project: "shop", Namespaces: []string{"shop-b", "shop.a"}})
	if err != nil || !strings.Contains(q, `namespace=~"shop-b|shop\\.a"`) || strings.Contains(q, "project=") || !strings.Contains(q, `|= "event=process_exec"`) {
		t.Fatalf("query %s, %v", q, err)
	}
	if _, err := proc.streamQuery(siemScope{Cluster: "dev", Project: "shop"}); !errors.Is(err, ErrSiemNoScope) {
		t.Fatalf("a workspace without namespaces read %v", err)
	}
	// A value stays inside its quotes.
	odd := SiemDetectionRule{SiemRule: SiemRule{Title: "Quote", Severity: "low"}, Source: "hosts", Query: `service:a"}b`, Window: 5, Threshold: 1}
	if err := odd.Normalize(); err != nil {
		t.Fatal(err)
	}
	q, _ = odd.streamQuery(siemScope{Cluster: "dev", Project: "vm"})
	if !strings.Contains(q, "service_name=~"+quote(regexp.QuoteMeta(`a"}b`))) {
		t.Fatalf("a value left its quotes: %s", q)
	}
}

func TestSiemCustomRuleChecks(t *testing.T) {
	ok := SiemDetectionRule{SiemRule: SiemRule{Title: "Root shell", Severity: "high", Tactic: "Execution", TechniqueID: "t1059.004"},
		Source: "processes", Query: "/bin/bash", Window: 15, Threshold: 3}
	if err := ok.Normalize(); err != nil || ok.TechniqueID != "T1059.004" || ok.Kind != siemThreshold || ok.BuiltIn {
		t.Fatalf("a good rule: %v %+v", err, ok)
	}
	bad := []func(r *SiemDetectionRule){
		func(r *SiemDetectionRule) { r.Title = "x" },
		func(r *SiemDetectionRule) { r.Severity = "urgent" },
		func(r *SiemDetectionRule) { r.Source = "threats" },
		func(r *SiemDetectionRule) { r.Query = "  " },
		func(r *SiemDetectionRule) { r.Window = 7 },
		func(r *SiemDetectionRule) { r.Threshold = 0 },
		func(r *SiemDetectionRule) { r.Tactic = "Fun" },
		func(r *SiemDetectionRule) { r.TechniqueID = "1059" },
	}
	for i, change := range bad {
		r := ok
		change(&r)
		if err := r.Normalize(); !errors.Is(err, ErrInvalidSiemRule) {
			t.Fatalf("change %d was accepted: %v", i, err)
		}
	}
}

func TestSiemThresholdFiresOncePerWorkloadWithSamples(t *testing.T) {
	logs := &ruleLogs{
		vector: func(string, time.Time) []Sample {
			return []Sample{
				{Labels: map[string]string{"cluster": "dev", "project": "shop", "namespace": "web", "pod": "api-6d9f7b8c5d-abcde"}, Value: 30},
				{Labels: map[string]string{"cluster": "dev", "project": "shop", "namespace": "web", "pod": "api-6d9f7b8c5d-fghij"}, Value: 25},
				{Labels: map[string]string{"cluster": "dev", "project": "shop", "namespace": "web", "pod": "admin-7c8d9e6f5a-zzzzz"}, Value: 49},
			}
		},
		streams: func(string, time.Time, time.Time) []LogStream {
			return []LogStream{{Labels: map[string]string{"pod": "api-6d9f7b8c5d-abcde", "node": "n1"}, Lines: []LogEntry{
				{Time: ruleNow.Add(-2 * time.Minute), Line: `10.1.2.3 - - "POST /login HTTP/1.1" 401 user=alice login failed`},
				{Time: ruleNow.Add(-time.Minute), Line: `10.1.2.3 - - "POST /login HTTP/1.1" 401 user=bob login failed`},
			}}}
		},
	}
	e := &siemEngine{logs: logs}
	r := builtin(t, "SA-001")
	win := siemWindow{Start: ruleNow.Add(-10 * time.Minute), End: ruleNow}
	res, err := e.evaluate(context.Background(), r, siemScope{Cluster: "dev", Project: "shop"}, win)
	if err != nil {
		t.Fatal(err)
	}
	batches := groupHits(res.Hits)
	if len(batches) != 1 || batches[0].Key != (siemKey{"dev", "web", "api", "SA-001"}) || batches[0].Count != 55 {
		t.Fatalf("batches %+v", batches)
	}
	b := batches[0]
	if len(b.Samples) != 2 || b.Samples[0].Line == "" || len(b.Entities.IPs) != 1 || b.Entities.IPs[0].Name != "10.1.2.3" ||
		len(b.Entities.Users) != 2 || len(b.Entities.Paths) != 1 || b.Entities.Paths[0].Name != "/login" {
		t.Fatalf("evidence %+v %+v", b.Samples, b.Entities)
	}
	if !strings.HasPrefix(logs.queries[0], "sum by (cluster, project, namespace, pod) (count_over_time({cluster=\"dev\", project=\"shop\"") ||
		!strings.HasSuffix(logs.queries[0], "[10m]))") {
		t.Fatalf("count query %s", logs.queries[0])
	}
	if !strings.Contains(logs.queries[1], `pod=~"api-6d9f7b8c5d-abcde|api-6d9f7b8c5d-fghij"`) {
		t.Fatalf("sample read %s", logs.queries[1])
	}
}

func TestSiemNewValueLearnsBeforeItReports(t *testing.T) {
	for _, prefix := range []string{"Dec 15 10:00:00 vm1 sshd[123]: ", ""} {
		testNewValueLearns(t, prefix)
	}
}

// testNewValueLearns runs SH-005 on syslog lines (prefix) or journal ones (none).
func testNewValueLearns(t *testing.T, prefix string) {
	line := func(user string, at time.Time) LogEntry {
		return LogEntry{Time: at, Line: prefix + "pam_unix(sshd:session): session opened for user " + user + "(uid=1000) by (uid=0)"}
	}
	logs := &ruleLogs{streams: func(string, time.Time, time.Time) []LogStream {
		return []LogStream{{Labels: map[string]string{"cluster": "vms", "project": "vms", "node": "vm1"},
			Lines: []LogEntry{line("itdev", ruleNow.Add(-3*time.Minute)), line("mallory", ruleNow.Add(-2*time.Minute)), line("mallory", ruleNow.Add(-time.Minute))}}}
	}}
	r := builtin(t, "SH-005")
	win := siemWindow{Start: ruleNow.Add(-10 * time.Minute), End: ruleNow}
	scope := "vms//vm1"
	cases := []struct {
		name  string
		seen  ruleSeen
		hits  int
		value string
	}{
		{"a host seen for the first time learns", ruleSeen{}, 0, ""},
		{"a host still learning stays quiet", ruleSeen{scope: {Since: ruleNow.Add(-24 * time.Hour), Values: map[string]bool{"itdev": true}}}, 0, ""},
		{"after learning a new user is reported once", ruleSeen{scope: {Since: ruleNow.Add(-8 * 24 * time.Hour), Values: map[string]bool{"itdev": true}}}, 1, "mallory"},
	}
	for _, c := range cases {
		e := &siemEngine{logs: logs, seen: c.seen}
		res, err := e.evaluate(context.Background(), r, siemScope{}, win)
		if err != nil {
			t.Fatal(err)
		}
		if len(res.Hits) != c.hits || len(res.Seen) != 2 {
			t.Fatalf("%s: hits %+v seen %+v", c.name, res.Hits, res.Seen)
		}
		if c.hits == 1 && (res.Hits[0].Users[0] != c.value || res.Hits[0].Count != 2 || res.Hits[0].Workload != "vm1" || res.Hits[0].Namespace != "") {
			t.Fatalf("%s: hit %+v", c.name, res.Hits[0])
		}
	}
}

func TestSiemLoginAfterFailures(t *testing.T) {
	for _, prefix := range []string{"sshd[9]: ", ""} {
		testLoginAfterFailures(t, prefix)
	}
}

// testLoginAfterFailures runs SH-002 on syslog lines (prefix) or journal ones (none).
func testLoginAfterFailures(t *testing.T, prefix string) {
	fail := func(at time.Time) LogEntry {
		return LogEntry{Time: at, Line: prefix + "Failed password for invalid user admin from 203.0.113.9 port 51515 ssh2"}
	}
	ok := LogEntry{Time: ruleNow.Add(-time.Minute), Line: prefix + "Accepted password for deploy from 203.0.113.9 port 51600 ssh2"}
	build := func(failures int, success LogEntry) []LogStream {
		lines := []LogEntry{success}
		for i := 0; i < failures; i++ {
			lines = append(lines, fail(ruleNow.Add(-time.Duration(10+i)*time.Minute)))
		}
		return []LogStream{{Labels: map[string]string{"cluster": "vms", "project": "vms", "node": "vm1"}, Lines: lines}}
	}
	r := builtin(t, "SH-002")
	win := siemWindow{Start: ruleNow.Add(-5 * time.Minute), End: ruleNow}
	for _, c := range []struct {
		failures int
		success  LogEntry
		want     int
	}{{5, ok, 1}, {4, ok, 0}, {6, LogEntry{Time: ruleNow.Add(-20 * time.Minute), Line: ok.Line}, 0}} {
		streams := build(c.failures, c.success)
		e := &siemEngine{logs: &ruleLogs{streams: func(string, time.Time, time.Time) []LogStream { return streams }}}
		res, err := e.evaluate(context.Background(), r, siemScope{}, win)
		if err != nil {
			t.Fatal(err)
		}
		batches := groupHits(res.Hits)
		if len(batches) != c.want {
			t.Fatalf("%d failures: %+v", c.failures, batches)
		}
		if c.want == 1 && (batches[0].Count != 1 || batches[0].Entities.IPs[0].Name != "203.0.113.9" || len(batches[0].Samples) != 5) {
			t.Fatalf("evidence %+v", batches[0])
		}
	}
}

func threatStream(lines ...string) []LogStream {
	entries := []LogEntry{}
	for i, l := range lines {
		entries = append(entries, LogEntry{Time: ruleNow.Add(-time.Duration(len(lines)-i) * 2 * time.Minute), Line: l})
	}
	return []LogStream{{Labels: map[string]string{"cluster": "dev", "node": "n1", "source": "artemis-threat"}, Lines: entries}}
}

func TestSiemCorrelationsOverAgentDetections(t *testing.T) {
	td := func(rule, sev, ns, workload string) string {
		return "event=threat rule=" + rule + " severity=" + sev + " binary=/bin/sh parent=/usr/bin/node namespace=" + ns + " workload=" + workload + " pod=" + workload + "-6d9f7b8c5d-abcde"
	}
	win := siemWindow{Start: ruleNow.Add(-5 * time.Minute), End: ruleNow}
	run := func(id string, streams []LogStream, m *ruleMetrics) []siemBatch {
		e := &siemEngine{logs: &ruleLogs{streams: func(string, time.Time, time.Time) []LogStream { return streams }}, metrics: m}
		if m == nil {
			e.metrics = nil
		}
		res, err := e.evaluate(context.Background(), builtin(t, id), siemScope{}, win)
		if err != nil {
			t.Fatal(err)
		}
		return groupHits(res.Hits)
	}
	// Two techniques on one workload, the second inside the window.
	chain := threatStream(td("TD-001", "high", "web", "api"), td("TD-006", "low", "web", "api"), td("TD-003", "high", "web", "api"))
	if b := run("SE-001", chain, nil); len(b) != 1 || b[0].Key.Workload != "api" || b[0].Count != 1 || len(b[0].Samples) != 2 {
		t.Fatalf("chain %+v", b)
	}
	// The same technique twice is not a chain, and a new program does not count.
	if b := run("SE-001", threatStream(td("TD-003", "high", "web", "api"), td("TD-006", "low", "web", "api"), td("TD-003", "high", "web", "api")), nil); len(b) != 0 {
		t.Fatalf("one technique made a chain: %+v", b)
	}
	// One detection on three workloads is the cluster's signal.
	wide := threatStream(td("TD-004", "medium", "web", "api"), td("TD-004", "medium", "web", "cart"), td("TD-004", "medium", "ops", "cron"))
	b := run("SE-002", wide, nil)
	if len(b) != 3 {
		t.Fatalf("spread %+v", b)
	}
	for _, x := range b {
		// Each workload's signal holds its own pods only.
		if x.Key.Rule != "SE-002" || x.Key.Namespace == "" || len(x.Entities.Pods) != 1 || !strings.HasPrefix(x.Entities.Pods[0].Name, x.Key.Workload+"-") ||
			!strings.Contains(x.Samples[0].Line, "also on 2 other workloads of dev within 1h") {
			t.Fatalf("spread signal %+v", x)
		}
	}
	// Reachable from the internet: SE-004 fires; unreachable: nothing.
	exposed := &ruleMetrics{answer: func(q string) []Sample {
		if strings.Contains(q, `remote_service="external"`) {
			return []Sample{{Labels: map[string]string{"owner_kind": "ReplicaSet", "owner_name": "api-6d9f7b8c5d"}}}
		}
		return nil
	}}
	one := threatStream(td("TD-003", "high", "web", "api"))
	if b := run("SE-004", one, exposed); len(b) != 1 || b[0].Severity != "high" || !strings.Contains(b[0].Samples[0].Line, "internet") {
		t.Fatalf("exposed %+v", b)
	}
	if b := run("SE-004", one, &ruleMetrics{}); len(b) != 0 {
		t.Fatalf("unexposed %+v", b)
	}
}

// SE-003 joins a high detection with a known-exploited vulnerability of the
// workload's images. The matcher writes CVE series once per match, so the
// fake answers only a read through its window: a bare read between two
// matches finds none, which left the rule blind about half the time.
func TestSiemKnownExploitedWorkload(t *testing.T) {
	line := "event=threat rule=TD-003 severity=high binary=/tmp/x/node parent=/bin/sh namespace=web workload=api pod=api-6d9f7b8c5d-abcde"
	win := siemWindow{Start: ruleNow.Add(-5 * time.Minute), End: ruleNow}
	m := &ruleMetrics{answer: func(q string) []Sample {
		switch {
		case strings.Contains(q, "artemis_container_image_info"):
			return []Sample{{Labels: map[string]string{"image_id": "sha256:abc"}}}
		case strings.Contains(q, "last_over_time(artemis_image_vulnerability{") && strings.Contains(q, "["+matcherWindow+"])"):
			return []Sample{{Labels: map[string]string{"vuln": "CVE-2024-0001"}}, {Labels: map[string]string{"vuln": "CVE-2024-0002"}}}
		}
		return nil
	}}
	run := func(x ExploitReader) []siemBatch {
		e := &siemEngine{logs: &ruleLogs{streams: func(string, time.Time, time.Time) []LogStream { return threatStream(line) }}, metrics: m, exploits: x}
		res, err := e.evaluate(context.Background(), builtin(t, "SE-003"), siemScope{}, win)
		if err != nil {
			t.Fatal(err)
		}
		return groupHits(res.Hits)
	}
	b := run(fakeExploits{"CVE-2024-0002": {KEV: &KEV{}}})
	if len(b) != 1 || b[0].Severity != "critical" || b[0].Key.Workload != "api" || !strings.Contains(b[0].Samples[0].Line, "known-exploited CVE-2024-0002") {
		t.Fatalf("known exploited %+v", b)
	}
	if b := run(fakeExploits{}); len(b) != 0 {
		t.Fatalf("no known-exploited vulnerability, still %+v", b)
	}
	// A catalogue that cannot be read fails the run: it must not pass for "none".
	e := &siemEngine{logs: &ruleLogs{streams: func(string, time.Time, time.Time) []LogStream { return threatStream(line) }}, metrics: m, exploits: noKEV{}}
	if res, err := e.evaluate(context.Background(), builtin(t, "SE-003"), siemScope{}, win); err == nil || !strings.Contains(err.Error(), "CISA KEV") {
		t.Fatalf("without the catalogue: %+v, %v", res, err)
	}
}

// noKEV answers as the reader does while the catalogue cannot be read.
type noKEV struct{}

func (noKEV) Exploits(context.Context, []string) (map[string]Exploitability, map[string]string) {
	return map[string]Exploitability{}, map[string]string{"kev": "unavailable", "epss": "ok"}
}

func TestSiemStableName(t *testing.T) {
	for in, want := range map[string]string{
		"crb-062eb83279634a85adfab8ef7e8de5b0":           "crb-*",
		"deploy-sa-1b4e28ba-2fa1-11d2-883f-0016d3cca427": "deploy-sa-*",
		"cluster-admin":    "cluster-admin",
		"api":              "api",
		"web-deadbeefcafe": "web-deadbeefcafe", // no digit: a word, not a generated name
		"0123456789abcdef": "0123456789abcdef",
		"svc.a1b2c3d4":     "svc.*",
	} {
		if got := stableName(in); got != want {
			t.Fatalf("stableName(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestSiemDriftReportsWhatIsNew(t *testing.T) {
	m := &ruleMetrics{answer: func(string) []Sample {
		return []Sample{{Labels: map[string]string{"cluster": "dev", "namespace": "web", "workload": "api", "workload_kind": "Deployment", "control": "AE-001"}, Value: 1}}
	}}
	e := &siemEngine{metrics: m}
	res, err := e.evaluate(context.Background(), builtin(t, "SP-001"), siemScope{}, siemWindow{Start: ruleNow.Add(-5 * time.Minute), End: ruleNow})
	if err != nil {
		t.Fatal(err)
	}
	if len(res.Hits) != 1 || res.Hits[0].Workload != "api" || !strings.Contains(res.Hits[0].Line, "AE-001 (privileged container)") {
		t.Fatalf("hits %+v", res.Hits)
	}
	q := m.queries[0]
	for _, want := range []string{"unless on (cluster, namespace, workload, control)", "[24h] offset 5m", `workload_kind!="Job"`, "artemis_pod_tags[1h] offset 24h", `namespace!=""`} {
		if !strings.Contains(q, want) {
			t.Fatalf("drift query lacks %s: %s", want, q)
		}
	}
	if q := builtin(t, "SP-003").driftQuery(siemScope{}, 5*time.Minute); !strings.Contains(q, `namespace=""`) || !strings.Contains(q, "artemis_posture_scan_timestamp_seconds[1h] offset 24h") {
		t.Fatalf("cluster-wide drift %s", q)
	}
}

// memRuleStore is an in-memory siemRuleStore.
type memRuleStore struct {
	ruleSeen
	cursors  map[string]time.Time
	ingested map[string][]siemBatch
	windows  []time.Time
	states   map[string]SiemRuleState
	custom   []SiemDetectionRule
	settings []SiemRuleSetting
	projects []ProjectRef
	learned  map[string]bool
	recorded []siemSeenValue
}

func newMemRuleStore() *memRuleStore {
	return &memRuleStore{ruleSeen: ruleSeen{}, cursors: map[string]time.Time{}, ingested: map[string][]siemBatch{}, states: map[string]SiemRuleState{}, learned: map[string]bool{}}
}

func (m *memRuleStore) SiemCursor(_ context.Context, source string) (*time.Time, error) {
	if at, ok := m.cursors[source]; ok {
		return &at, nil
	}
	return nil, nil
}

func (m *memRuleStore) IngestSiem(_ context.Context, source string, until time.Time, batches []siemBatch, _ time.Time) (int, error) {
	m.cursors[source] = until
	m.windows = append(m.windows, until)
	m.ingested[source] = append(m.ingested[source], batches...)
	return len(batches), nil
}

func (m *memRuleStore) RecordSiemSeen(_ context.Context, rule string, values []siemSeenValue, since time.Time, learned bool) error {
	if learned {
		m.learned[rule] = true
	}
	for _, v := range values {
		k := m.ruleSeen[v.Scope]
		if k == nil {
			k = &siemKnown{Since: since, Values: map[string]bool{}}
			m.ruleSeen[v.Scope] = k
		}
		k.Values[v.Value] = true
	}
	m.recorded = append(m.recorded, values...)
	return nil
}

func (m *memRuleStore) SiemLearned(_ context.Context, rule string) (bool, error) {
	return m.learned[rule], nil
}
func (m *memRuleStore) CustomSiemRules(context.Context, string, string) ([]SiemDetectionRule, error) {
	return m.custom, nil
}
func (m *memRuleStore) SiemRuleSettings(context.Context) ([]SiemRuleSetting, error) {
	return m.settings, nil
}
func (m *memRuleStore) SiemRuleStates(context.Context) (map[string]SiemRuleState, error) {
	out := map[string]SiemRuleState{}
	for k, v := range m.states {
		out[k] = v
	}
	return out, nil
}
func (m *memRuleStore) SaveSiemRuleState(_ context.Context, s SiemRuleState) error {
	m.states[s.Rule] = s
	return nil
}
func (m *memRuleStore) Projects(context.Context) ([]ProjectRef, error) { return m.projects, nil }

func testRunner(store *memRuleStore, logs *ruleLogs, at *time.Time) *SiemRuleRunner {
	return &SiemRuleRunner{store: store, logs: logs, interval: time.Minute, now: func() time.Time { return *at },
		log:        func(context.Context, string, error) {},
		namespaces: func(context.Context, Workspace) ([]string, error) { return []string{"web"}, nil }}
}

func TestSiemRuleRunnerReadsEachWindowOnce(t *testing.T) {
	store := newMemRuleStore()
	logs := &ruleLogs{}
	at := ruleNow.Add(2 * time.Minute)
	runner := testRunner(store, logs, &at)
	if err := runner.Pass(context.Background()); err != nil {
		t.Fatal(err)
	}
	// SH-001 (10 minutes) read the window that ended at 10:00.
	if got := store.cursors["rule:SH-001"]; !got.Equal(ruleNow) {
		t.Fatalf("SH-001 cursor %v", got)
	}
	// Application-log rules are off without a workspace that wants them.
	if _, ran := store.cursors["rule:SA-001"]; ran {
		t.Fatal("SA-001 ran without a workspace turning it on")
	}
	before := len(store.windows)
	if err := runner.Pass(context.Background()); err != nil || len(store.windows) != before {
		t.Fatalf("a second pass in the same minute read again: %v %d → %d", err, before, len(store.windows))
	}
	// 25 minutes later: two more SH-001 windows, nothing twice.
	at = at.Add(25 * time.Minute)
	if err := runner.Pass(context.Background()); err != nil {
		t.Fatal(err)
	}
	if got := store.cursors["rule:SH-001"]; !got.Equal(ruleNow.Add(20 * time.Minute)) {
		t.Fatalf("SH-001 cursor after catching up %v", got)
	}
	if st := store.states["SH-001"]; st.LastOK == nil || st.Failures != 0 {
		t.Fatalf("state %+v", st)
	}
	// A rule turned on in a workspace reads only that workspace.
	store.projects = []ProjectRef{{Workspace: Workspace{Cluster: "dev", Project: "shop"}}, {Workspace: Workspace{Cluster: "dev", Project: "other"}}}
	store.settings = []SiemRuleSetting{{Cluster: "dev", Project: "shop", Rule: "SA-001", Enabled: true}}
	logs.queries = nil
	at = at.Add(10 * time.Minute)
	if err := runner.Pass(context.Background()); err != nil {
		t.Fatal(err)
	}
	read := false
	for _, q := range logs.queries {
		if strings.Contains(q, "login failed") {
			read = true
			if !strings.Contains(q, `project="shop"`) || strings.Contains(q, `project="other"`) {
				t.Fatalf("SA-001 read outside its workspace: %s", q)
			}
		}
	}
	if !read {
		t.Fatal("SA-001 did not run after a workspace turned it on")
	}
}

func TestSiemRuleRunnerPausesAFailingRule(t *testing.T) {
	store := newMemRuleStore()
	logs := &ruleLogs{err: errors.New("log store busy")}
	at := ruleNow
	runner := testRunner(store, logs, &at)
	for i := 0; i < 3; i++ {
		_ = runner.Pass(context.Background())
		at = at.Add(time.Minute)
	}
	st := store.states["SH-001"]
	if st.Failures != 3 || st.PausedUntil == nil || st.LastError == "" || st.LastOK != nil {
		t.Fatalf("state after three failures %+v", st)
	}
	if _, ok := store.cursors["rule:SH-001"]; ok {
		t.Fatal("a failed window moved the cursor")
	}
	// While paused the rule is not read.
	logs.queries = nil
	_ = runner.Pass(context.Background())
	for _, q := range logs.queries {
		if strings.Contains(q, "failed password") {
			t.Fatalf("a paused rule read: %s", q)
		}
	}
}

func TestSiemNewValueRuleLearnsItsFirstWeekAtOnce(t *testing.T) {
	store := newMemRuleStore()
	logs := &ruleLogs{vector: func(q string, _ time.Time) []Sample {
		if !strings.Contains(q, "logfmt user") {
			return nil
		}
		return []Sample{{Labels: map[string]string{"cluster": "dev", "project": "shop", "namespace": "db", "instance": "postgresql://shop-db.postgres.example.com:5432/app", "user": "app"}, Value: 9}}
	}}
	at := ruleNow.Add(time.Minute)
	runner := testRunner(store, logs, &at)
	if err := runner.Pass(context.Background()); err != nil {
		t.Fatal(err)
	}
	if !store.learned["SD-001"] || store.ruleSeen["dev/db/shop-db"] == nil || !store.ruleSeen["dev/db/shop-db"].Values["app"] {
		t.Fatalf("SD-001 did not learn: %+v %+v", store.learned, store.ruleSeen)
	}
	if len(store.ingested["rule:SD-001"]) != 0 {
		t.Fatalf("a learned user was reported: %+v", store.ingested["rule:SD-001"])
	}
	// A new user on the learned server is reported.
	logs.vector = func(q string, _ time.Time) []Sample {
		return []Sample{{Labels: map[string]string{"cluster": "dev", "project": "shop", "namespace": "db", "instance": "postgresql://shop-db.postgres.example.com:5432/app", "user": "intruder"}, Value: 2}}
	}
	at = at.Add(10 * time.Minute)
	if err := runner.Pass(context.Background()); err != nil {
		t.Fatal(err)
	}
	got := store.ingested["rule:SD-001"]
	if len(got) != 1 || got[0].Key != (siemKey{"dev", "db", "shop-db", "SD-001"}) || got[0].Entities.Users[0].Name != "intruder" {
		t.Fatalf("new user %+v", got)
	}
}

func TestSiemVisibilityHonoursWorkspaces(t *testing.T) {
	r := builtin(t, "SE-001")
	v := siemVisibility{byNamespace: map[string][]string{"dev/web": {"shop"}, "dev/both": {"shop", "blog"}}, byCluster: map[string][]string{"dev": {"shop", "blog"}}}
	off := siemSettingsOf([]SiemRuleSetting{{Cluster: "dev", Project: "shop", Rule: "SE-001", Enabled: false}})
	hits := []siemHit{
		{Cluster: "dev", Namespace: "web", Workload: "a"},
		{Cluster: "dev", Namespace: "both", Workload: "b"},
		{Cluster: "dev", Namespace: "", Workload: "c"},
		{Cluster: "dev", Namespace: "lost", Workload: "d"},
	}
	kept := v.keep(r, hits, off)
	names := []string{}
	for _, h := range kept {
		names = append(names, h.Workload)
	}
	if strings.Join(names, ",") != "b,c,d" {
		t.Fatalf("kept %v", names)
	}
}

func TestSiemRulesPageAndTest(t *testing.T) {
	page := BuildSiemRulesPage(Workspace{Cluster: "dev", Project: "shop"},
		[]SiemDetectionRule{{SiemRule: SiemRule{ID: "CR-7", Title: "Mine", Severity: "low"}, Source: "hosts", Kind: siemThreshold, DefaultOn: true}},
		[]SiemRuleSetting{{Cluster: "dev", Project: "shop", Rule: "SA-002", Enabled: true}, {Cluster: "dev", Project: "shop", Rule: "SH-001", Enabled: false}},
		map[string]SiemRuleState{"SE-001": {Rule: "SE-001", Signals: 2}}, map[string]SiemRuleCount{"SE-001": {Open: 3, Recent: 1}, "TD-003": {Open: 2, Recent: 1}}, true, ruleNow)
	rows := map[string]SiemRuleRow{}
	for _, r := range page.Rules {
		rows[r.ID] = r
	}
	if !rows["SA-002"].Enabled || rows["SA-001"].Enabled || rows["SH-001"].Enabled || !rows["CR-7"].Enabled || rows["SE-001"].OpenSignals != 3 ||
		rows["SE-001"].State == nil || rows["SH-001"].SourceLabel == "" || len(page.Sources) == 0 {
		t.Fatalf("page %+v", rows)
	}
	if len(page.AgentRules) != len(SiemRules) || page.AgentRules[2].ID != "TD-003" || page.AgentRules[2].OpenSignals != 2 {
		t.Fatalf("agent rules %+v", page.AgentRules)
	}
	logs := &ruleLogs{
		matrix: func(string) []Series {
			return []Series{{Labels: map[string]string{"cluster": "dev", "project": "shop", "node": "vm1"}, Points: []Point{{T: 1, V: 2}, {T: 2, V: 7}, {T: 3, V: 5}}}}
		},
		streams: func(string, time.Time, time.Time) []LogStream {
			return []LogStream{{Labels: map[string]string{"node": "vm1"}, Lines: []LogEntry{{Time: ruleNow, Line: "kernel: oops"}}}}
		},
	}
	s := &Service{lt: nil, now: func() time.Time { return ruleNow }}
	if _, err := s.TestSiemRule(context.Background(), Workspace{Cluster: "dev", Project: "vms"}, nil, SiemDetectionRule{}); !errors.Is(err, ErrLogsUnavailable) {
		t.Fatalf("without logs: %v", err)
	}
	result, err := testSiemRuleWith(context.Background(), logs, ruleNow, Workspace{Cluster: "dev", Project: "vms"}, nil,
		SiemDetectionRule{SiemRule: SiemRule{Title: "Kernel oops", Severity: "medium"}, Source: "hosts", Query: "oops", Window: 10, Threshold: 5})
	if err != nil {
		t.Fatal(err)
	}
	if result.Range != "24h" || result.Windows != 2 || result.Signals != 1 || result.Matches != 14 || len(result.Samples) != 1 || result.Targets[0].Name != "vm1" {
		t.Fatalf("test %+v", result)
	}
}

// pipelineMatches applies a rule's line filters (|= and |~) to a line as the
// log store does: its regular expressions are Go's RE2.
func pipelineMatches(t *testing.T, pipeline, line string) bool {
	t.Helper()
	rest := strings.TrimSpace(pipeline)
	for rest != "" {
		op := rest[:2]
		if op != "|=" && op != "|~" {
			t.Fatalf("filter %q", rest)
		}
		rest = strings.TrimSpace(rest[2:])
		lit, err := strconv.QuotedPrefix(rest)
		if err != nil {
			t.Fatalf("filter %q: %v", rest, err)
		}
		rest = strings.TrimSpace(rest[len(lit):])
		val, _ := strconv.Unquote(lit)
		if op == "|=" && !strings.Contains(line, val) || op == "|~" && !regexp.MustCompile(val).MatchString(line) {
			return false
		}
	}
	return true
}

// The host rules read sshd and account lines as the journal keeps them (the
// message alone) and as syslog files do (with "program[pid]:").
func TestSiemHostRulesReadJournalAndSyslogLines(t *testing.T) {
	cases := []struct {
		rule  string
		line  string
		match bool
		value string
	}{
		{"SH-001", "Failed password for root from 203.0.113.9 port 51515 ssh2", true, ""},
		{"SH-001", "Failed password for invalid user admin from 203.0.113.9 port 51515 ssh2", true, ""},
		{"SH-001", "Invalid user admin from 203.0.113.9 port 51515", true, ""},
		{"SH-001", "Failed publickey for root from 203.0.113.9 port 51515 ssh2: RSA SHA256:abc", true, ""},
		{"SH-001", "Dec 15 10:00:00 vm1 sshd[123]: Failed password for root from 203.0.113.9 port 51515 ssh2", true, ""},
		{"SH-001", "Accepted publickey for deploy from 10.0.0.5 port 50000 ssh2: RSA SHA256:abc", false, ""},
		{"SH-001", "Removed slice User Slice of UID 65534.", false, ""},
		{"SH-001", "login failed for user admin: invalid user name", false, ""},
		{"SH-002", "Accepted password for deploy from 203.0.113.9 port 51600 ssh2", true, ""},
		{"SH-002", "sshd[9]: Accepted keyboard-interactive/pam for deploy from 203.0.113.9 port 51600 ssh2", true, ""},
		{"SH-003", "Accepted publickey for root from 10.0.0.5 port 50000 ssh2: ED25519 SHA256:x", true, ""},
		{"SH-003", "pam_unix(sshd:session): session opened for user root(uid=0) by (uid=0)", true, ""},
		{"SH-003", "Dec 15 10:00:00 vm1 sshd[1]: pam_unix(sshd:session): session opened for user root by (uid=0)", true, ""},
		{"SH-003", "pam_unix(sudo:session): session opened for user root(uid=0) by alice(uid=1000)", false, ""},
		{"SH-003", "Accepted publickey for deploy from 10.0.0.5 port 50000 ssh2", false, ""},
		{"SH-004", "new user: name=mallory, UID=1001, GID=1001, home=/home/mallory, shell=/bin/bash, from=/dev/pts/0", true, ""},
		{"SH-004", "useradd[812]: new user: name=backdoor, UID=0, GID=0, home=/root, shell=/bin/bash, from=none", true, ""},
		{"SH-004", "new group: name=mallory, GID=1001", true, ""},
		{"SH-004", "add 'mallory' to group 'wheel'", true, ""},
		{"SH-004", "usermod[90]: add 'mallory' to shadow group 'sudo'", true, ""},
		{"SH-004", "add 'mallory' to group 'docker'", true, ""},
		{"SH-004", "user mallory added by root to group wheel", true, ""},
		{"SH-004", "new user: name=nginx, UID=990, GID=990, home=/var/lib/nginx, shell=/sbin/nologin, from=none", false, ""},
		{"SH-004", "new group: name=nginx, GID=990", false, ""},
		{"SH-004", "add 'mallory' to group 'video'", false, ""},
		{"SH-005", "pam_unix(sshd:session): session opened for user alice(uid=1000) by (uid=0)", true, "alice"},
		{"SH-005", "Dec 15 10:00:00 vm1 sshd[123]: pam_unix(sshd:session): session opened for user alice(uid=1000) by (uid=0)", true, "alice"},
		{"SH-005", "pam_unix(sudo:session): session opened for user root(uid=0) by alice(uid=1000)", false, ""},
		{"SH-006", "pam_unix(sudo:session): session opened for user root(uid=0) by alice(uid=1000)", true, "alice"},
		{"SH-006", "Dec 15 10:00:00 vm1 sudo[99]: pam_unix(sudo:session): session opened for user root by alice(uid=1000)", true, "alice"},
		{"SH-006", "pam_unix(sshd:session): session opened for user root(uid=0) by (uid=0)", false, ""},
	}
	for _, c := range cases {
		r := builtin(t, c.rule)
		if got := pipelineMatches(t, r.pipeline, c.line); got != c.match {
			t.Errorf("%s on %q: match %v, want %v", c.rule, c.line, got, c.match)
			continue
		}
		if c.value != "" {
			if m := r.valuePattern.FindStringSubmatch(c.line); m == nil || m[1] != c.value {
				t.Errorf("%s value of %q: %v, want %s", c.rule, c.line, m, c.value)
			}
		}
	}
	// What the sequence rule reads from both kinds of line.
	for _, line := range []string{"Failed password for invalid user admin from 203.0.113.9 port 51515 ssh2", "sshd[9]: Invalid user admin from 203.0.113.9 port 51515"} {
		if !sshFailure.MatchString(line) || sshFrom.FindStringSubmatch(line)[1] != "203.0.113.9" || sshUser.FindStringSubmatch(line)[1] != "admin" {
			t.Errorf("failure %q", line)
		}
	}
	if m := sshSuccess.FindStringSubmatch("Accepted publickey for deploy from 203.0.113.9 port 51600 ssh2: ED25519 SHA256:x"); m == nil || m[2] != "deploy" || m[3] != "203.0.113.9" {
		t.Errorf("success %v", m)
	}
}

func TestSiemDatabaseSessionsLearnOnTheirOwn(t *testing.T) {
	const instance = "sqlserver://erp-db:1433/erp"
	count := func(op, user string) Sample {
		return Sample{Labels: map[string]string{"cluster": "dev", "project": "shop", "namespace": "", "instance": instance, "op": op, "user": user}, Value: 3}
	}
	logs := &ruleLogs{
		vector: func(q string, _ time.Time) []Sample {
			return []Sample{count("activity", `CORP\svc-new`), count("session", `CORP\svc-new`), count("wait_event", `CORP\svc-new`)}
		},
		streams: func(string, time.Time, time.Time) []LogStream {
			line := func(ip string) LogEntry {
				return LogEntry{Time: ruleNow, Line: `level="info" datname="erp" user="CORP\\svc-new" app="bcp" client="` + ip + `"`}
			}
			return []LogStream{{Labels: map[string]string{"cluster": "dev", "project": "shop", "instance": instance, "op": "session"}, Lines: []LogEntry{line("10.20.4.30"), line("10.20.4.31")}}}
		},
	}
	month := ruleNow.Add(-30 * 24 * time.Hour)
	seen := ruleSeen{"dev//erp-db": {Since: month, Values: map[string]bool{`CORP\svc-new`: true}}}
	engine := &siemEngine{logs: logs, seen: seen}
	win := siemWindow{Start: ruleNow.Add(-10 * time.Minute), End: ruleNow}
	run := func() siemResult {
		t.Helper()
		engine.watchedReads = nil
		res, err := engine.newValue(context.Background(), builtin(t, "SD-001"), siemScope{Cluster: "dev", Project: "shop"}, win)
		if err != nil {
			t.Fatal(err)
		}
		return res
	}
	// The day the agent starts writing sessions: nothing to report, and the
	// server's sessions are now being learned.
	res := run()
	if len(res.Hits) != 0 || !slices.ContainsFunc(res.Seen, func(v siemSeenValue) bool { return v.Scope == "dev//erp-db#sessions" && v.Value == "" }) {
		t.Fatalf("first day: %+v", res)
	}
	// A week later a new login is news, with where it came from.
	seen["dev//erp-db#sessions"] = &siemKnown{Since: month, Values: map[string]bool{"sa": true}}
	logs.queries = nil
	res = run()
	if len(res.Hits) != 1 || strings.Join(res.Hits[0].Users, ",") != "svc-new" || strings.Join(res.Hits[0].IPs, ",") != "10.20.4.30,10.20.4.31" || !strings.Contains(res.Hits[0].Line, "bcp") {
		t.Fatalf("a new login: %+v", res.Hits)
	}
	if q := logs.queries[len(logs.queries)-1]; !strings.Contains(q, `| logfmt user | user="CORP\\svc-new" | instance="`+instance+`"`) || !strings.Contains(q, `project="shop"`) {
		t.Fatalf("lines read with %s", q)
	}
	// The other kinds of lines count together.
	if values, err := engine.values(context.Background(), builtin(t, "SD-001"), siemScope{Cluster: "dev", Project: "shop"}, win.Start, win.End); err != nil || len(values) != 2 || values[0].count != 6 {
		t.Fatalf("values: %+v %v", values, err)
	}
	// The dump tool rule reads the same lines, apart as well.
	seen["dev//erp-db#sessions"].Values = map[string]bool{}
	dumps, err := engine.newValue(context.Background(), builtin(t, "SD-003"), siemScope{Cluster: "dev", Project: "shop"}, win)
	if err != nil || len(dumps.Hits) != 1 || dumps.Hits[0].Binary != "bcp" || strings.Join(dumps.Hits[0].Users, ",") != "svc-new" {
		t.Fatalf("dump tool: %+v %v", dumps, err)
	}
}
