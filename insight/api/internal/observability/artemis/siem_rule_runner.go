package artemis

import (
	"context"
	"errors"
	"fmt"
	"sort"
	"strings"
	"time"
)

// SiemRuleRunner runs the detection rules once a minute on one replica (its
// own lease). Each rule walks the windows after its cursor in
// observability_siem_cursor ("rule:<id>"), at most siemWindowsPerPass a pass;
// a window's signals and the cursor are stored in one transaction
// (IngestSiem), so a failed window is read again whole and none twice. Every
// read is a background read: it waits for a free slot and stops while the
// hub is overloaded (limit.go).
type SiemRuleRunner struct {
	store      siemRuleStore
	logs       siemLogReader
	metrics    siemMetricReader
	exploits   ExploitReader
	namespaces func(ctx context.Context, w Workspace) ([]string, error)
	interval   time.Duration
	now        func() time.Time
	log        func(ctx context.Context, message string, err error)
	// byNamespace: which projects a namespace belongs to, read every 10 minutes.
	byNamespace map[string][]string
	readAt      time.Time
	// azure and azureChecks: Azure's activity log and who checked what.
	azure       siemAzureReader
	azureChecks azureSelectionReader
	signIns     siemSignInReader
}

// siemRuleStore is what the runner needs from Postgres.
type siemRuleStore interface {
	siemSeenReader
	SiemCursor(ctx context.Context, source string) (*time.Time, error)
	IngestSiem(ctx context.Context, source string, until time.Time, batches []siemBatch, now time.Time) (int, error)
	RecordSiemSeen(ctx context.Context, rule string, values []siemSeenValue, since time.Time, learned bool) error
	SiemLearned(ctx context.Context, rule string) (bool, error)
	CustomSiemRules(ctx context.Context, cluster, project string) ([]SiemDetectionRule, error)
	SiemRuleSettings(ctx context.Context) ([]SiemRuleSetting, error)
	SiemRuleStates(ctx context.Context) (map[string]SiemRuleState, error)
	SaveSiemRuleState(ctx context.Context, s SiemRuleState) error
	Projects(ctx context.Context) ([]ProjectRef, error)
}

const (
	// siemRuleCatchUp: a rule stopped longer than this starts again from now
	// minus this, instead of reading every window it missed.
	siemRuleCatchUp    = 6 * time.Hour
	siemWindowsPerPass = 6
	siemPauseAfter     = 3 // failures in a row before a rule waits
)

// NewSiemRuleRunner returns nil when the service cannot read logs.
func NewSiemRuleRunner(store siemRuleStore, svc *Service, log func(ctx context.Context, message string, err error)) *SiemRuleRunner {
	if store == nil || svc == nil || svc.lt == nil {
		return nil
	}
	r := &SiemRuleRunner{store: store, logs: svc.lt, exploits: svc.exploits, namespaces: svc.workspaceNamespaces,
		interval: time.Minute, now: time.Now, log: log}
	if svc.q != nil {
		r.metrics = svc.q
	}
	return r
}

// Run passes until ctx ends.
func (r *SiemRuleRunner) Run(ctx context.Context) {
	if r == nil {
		return
	}
	ticker := time.NewTicker(r.interval)
	defer ticker.Stop()
	for {
		if err := r.Pass(ctx); err != nil && ctx.Err() == nil {
			r.log(ctx, "observability siem: detection rules could not run", err)
		}
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
		}
	}
}

func (r *SiemRuleRunner) engine() *siemEngine {
	return &siemEngine{logs: r.logs, metrics: r.metrics, exploits: r.exploits, seen: r.store, azure: r.azure, signIns: r.signIns}
}

// Pass runs every rule that is on somewhere.
func (r *SiemRuleRunner) Pass(ctx context.Context) error {
	ctx = withBackground(ctx)
	now := r.now().UTC()
	custom, err := r.store.CustomSiemRules(ctx, "", "")
	if err != nil {
		return err
	}
	rules := append(SiemBuiltinRules(), custom...)
	list, err := r.store.SiemRuleSettings(ctx)
	if err != nil {
		return err
	}
	settings := siemSettingsOf(list)
	states, err := r.store.SiemRuleStates(ctx)
	if err != nil {
		return err
	}
	projects, err := r.store.Projects(ctx)
	if err != nil {
		return err
	}
	vis := r.visibility(ctx, projects, now)
	e := r.engine()
	if r.azureChecks != nil {
		if e.azureTargets, err = azureTargetsOf(ctx, r.azureChecks, projects); err != nil {
			// Its rules wait for the next pass; their cursors stay.
			r.log(ctx, "observability siem: the checked Azure resources could not be read", err)
			e.azureTargets = nil
		}
	}
	signIns := false
	if r.signIns != nil && len(e.azureTargets) > 0 {
		// Most organisations keep the sign-in log where nobody can read it:
		// its rules then do not run, rather than fail.
		if signIns, err = r.signIns.SignInsReady(ctx); err != nil {
			r.log(ctx, "observability siem: the workspaces with Azure's sign-in log could not be found", err)
		}
	}
	for i := range rules {
		rule := &rules[i]
		if rule.Source == siemAzureSource && len(e.azureTargets) == 0 || rule.Source == siemSignInSource && !signIns {
			continue
		}
		st := states[rule.ID]
		st.Rule = rule.ID
		if st.PausedUntil != nil && now.Before(*st.PausedUntil) {
			continue
		}
		if err := r.runRule(ctx, e, rule, settings, projects, vis, now, &st); err != nil {
			if errors.Is(err, errBackgroundPaused) || ctx.Err() != nil {
				return nil // the hub is busy or we stop: the next pass goes on
			}
		}
	}
	return nil
}

// siemSettings: rule|cluster|project → on.
type siemSettings map[string]bool

func siemSettingsOf(list []SiemRuleSetting) siemSettings {
	out := siemSettings{}
	for _, s := range list {
		out[s.Rule+"|"+s.Cluster+"|"+s.Project] = s.Enabled
	}
	return out
}

// enabled: a workspace's choice, else the rule's default (custom rules are on).
func (s siemSettings) enabled(rule *SiemDetectionRule, cluster, project string) bool {
	if on, ok := s[rule.ID+"|"+cluster+"|"+project]; ok {
		return on
	}
	return rule.DefaultOn || !rule.BuiltIn
}

// reachesEverything: a built-in rule on by default and light enough to read
// every cluster at once; its hits are dropped where no workspace wants them.
func (rule *SiemDetectionRule) reachesEverything() bool {
	src, _ := siemSourceOf(rule.Source)
	return rule.BuiltIn && rule.DefaultOn && !src.Heavy
}

// scopesFor: everything once, or the workspaces that turned the rule on.
func (r *SiemRuleRunner) scopesFor(ctx context.Context, rule *SiemDetectionRule, settings siemSettings, projects []ProjectRef) ([]siemScope, error) {
	if rule.reachesEverything() {
		return []siemScope{{}}, nil
	}
	src, _ := siemSourceOf(rule.Source)
	scopeOf := func(cluster, project string) (siemScope, error) {
		sc := siemScope{Cluster: cluster, Project: project}
		if !src.project && src.selector != "" {
			ns, err := r.namespaces(ctx, Workspace{Cluster: cluster, Project: project})
			if err != nil {
				return sc, err
			}
			sc.Namespaces = ns
		}
		return sc, nil
	}
	if !rule.BuiltIn {
		if !settings.enabled(rule, rule.Cluster, rule.Project) {
			return nil, nil
		}
		sc, err := scopeOf(rule.Cluster, rule.Project)
		return []siemScope{sc}, err
	}
	out := []siemScope{}
	seen := map[string]bool{}
	for _, p := range projects {
		k := p.Cluster + "|" + p.Project
		if seen[k] || !settings.enabled(rule, p.Cluster, p.Project) {
			continue
		}
		seen[k] = true
		sc, err := scopeOf(p.Cluster, p.Project)
		if err != nil {
			return nil, err
		}
		out = append(out, sc)
	}
	return out, nil
}

func (r *SiemRuleRunner) runRule(ctx context.Context, e *siemEngine, rule *SiemDetectionRule, settings siemSettings, projects []ProjectRef, vis siemVisibility, now time.Time, st *SiemRuleState) error {
	scopes, err := r.scopesFor(ctx, rule, settings, projects)
	if err != nil {
		return r.failed(ctx, rule, st, now, err)
	}
	if len(scopes) == 0 {
		return nil
	}
	source := siemRuleSource + rule.ID
	step := time.Duration(rule.Window) * time.Minute
	end := now.Add(-lokiIngestDelay)
	if siemReadsAzure(rule.Source) {
		end = now.Add(-azureActivityLag)
	}
	cursor, err := r.store.SiemCursor(ctx, source)
	if err != nil {
		return err
	}
	start := end.Truncate(step).Add(-step)
	if cursor != nil && cursor.After(end.Add(-siemRuleCatchUp)) {
		start = *cursor
	}
	learned := true
	if rule.Kind == siemNewValue {
		if learned, err = r.store.SiemLearned(ctx, rule.ID); err != nil {
			return err
		}
	}
	began := time.Now()
	ran, signals := false, 0
	for k := 0; k < siemWindowsPerPass && !start.Add(step).After(end); k++ {
		win := siemWindow{Start: start, End: start.Add(step)}
		if !learned {
			first := []siemSeenValue{}
			for _, sc := range scopes {
				values, err := e.learn(ctx, rule, sc, win.Start)
				if err != nil && !errors.Is(err, errNoScope) {
					return r.failed(ctx, rule, st, now, err)
				}
				first = append(first, values...)
			}
			if err := r.store.RecordSiemSeen(ctx, rule.ID, first, win.Start.Add(-siemLearning), true); err != nil {
				return r.failed(ctx, rule, st, now, err)
			}
			learned = true
		}
		hits, seen := []siemHit{}, []siemSeenValue{}
		for _, sc := range scopes {
			res, err := e.evaluate(ctx, rule, sc, win)
			if errors.Is(err, errNoScope) {
				continue
			}
			if err != nil {
				return r.failed(ctx, rule, st, now, err)
			}
			hits = append(hits, res.Hits...)
			seen = append(seen, res.Seen...)
		}
		if rule.reachesEverything() {
			hits = vis.keep(rule, hits, settings)
		}
		batches := groupHits(hits)
		if _, err := r.store.IngestSiem(ctx, source, win.End, batches, now); err != nil {
			return r.failed(ctx, rule, st, now, err)
		}
		if len(seen) > 0 {
			// After the signals: a value lost here is reported again, not missed.
			if err := r.store.RecordSiemSeen(ctx, rule.ID, seen, win.End, false); err != nil {
				r.log(ctx, "observability siem: rule "+rule.ID+" could not remember what it saw", err)
			}
		}
		signals += len(batches)
		start, ran = win.End, true
	}
	if !ran {
		return nil
	}
	st.LastRun, st.LastOK, st.Signals = &now, &now, signals
	st.LastError, st.Failures, st.PausedUntil = "", 0, nil
	st.DurationMS = time.Since(began).Milliseconds()
	return r.store.SaveSiemRuleState(ctx, *st)
}

// failed records a rule's failure; after siemPauseAfter in a row the rule
// waits 5 minutes, then 10, 20, 40, at most an hour, so a broken rule does
// not read the hub every minute. A busy hub is not the rule's fault.
func (r *SiemRuleRunner) failed(ctx context.Context, rule *SiemDetectionRule, st *SiemRuleState, now time.Time, err error) error {
	if errors.Is(err, errBackgroundPaused) || ctx.Err() != nil {
		return err
	}
	st.LastRun = &now
	st.LastError = clipLine(err.Error(), 300)
	st.Failures++
	if st.Failures >= siemPauseAfter {
		shift := st.Failures - siemPauseAfter
		if shift > 4 {
			shift = 4
		}
		wait := (5 * time.Minute) << shift
		if wait > time.Hour {
			wait = time.Hour
		}
		until := now.Add(wait)
		st.PausedUntil = &until
	}
	if serr := r.store.SaveSiemRuleState(ctx, *st); serr != nil {
		r.log(ctx, "observability siem: rule state could not be saved", serr)
	}
	r.log(ctx, "observability siem: rule "+rule.ID+" failed", err)
	return err
}

// siemVisibility says which workspaces see a hit: a project-labelled
// source's project, the projects of a namespace, or for the cluster's own
// hits every project registered on the cluster.
type siemVisibility struct {
	byNamespace map[string][]string
	byCluster   map[string][]string
}

func (r *SiemRuleRunner) visibility(ctx context.Context, projects []ProjectRef, now time.Time) siemVisibility {
	v := siemVisibility{byCluster: map[string][]string{}}
	for _, p := range projects {
		if !containsString(v.byCluster[p.Cluster], p.Project) {
			v.byCluster[p.Cluster] = append(v.byCluster[p.Cluster], p.Project)
		}
	}
	if r.metrics != nil && (r.byNamespace == nil || now.Sub(r.readAt) > 10*time.Minute) {
		rctx, cancel := readCtx(ctx)
		samples, err := r.metrics.Query(rctx, "group by (cluster, namespace, project) (last_over_time(artemis_pod_tags[1h]))", now)
		cancel()
		if err != nil {
			r.log(ctx, "observability siem: namespaces' projects could not be read", err)
		} else {
			m := map[string][]string{}
			for _, s := range samples {
				k := s.Labels["cluster"] + "/" + s.Labels["namespace"]
				if p := s.Labels["project"]; p != "" && !containsString(m[k], p) {
					m[k] = append(m[k], p)
				}
			}
			r.byNamespace, r.readAt = m, now
		}
	}
	v.byNamespace = r.byNamespace
	return v
}

// keep drops the hits that every workspace seeing them turned the rule off
// for; a hit no workspace sees yet is kept.
func (v siemVisibility) keep(rule *SiemDetectionRule, hits []siemHit, settings siemSettings) []siemHit {
	out := make([]siemHit, 0, len(hits))
	for _, h := range hits {
		var projects []string
		switch {
		case h.Project != "":
			projects = []string{h.Project}
		case h.Namespace == "":
			projects = v.byCluster[h.Cluster]
		default:
			projects = v.byNamespace[h.Cluster+"/"+h.Namespace]
		}
		keep := len(projects) == 0
		for _, p := range projects {
			if settings.enabled(rule, h.Cluster, p) {
				keep = true
				break
			}
		}
		if keep {
			out = append(out, h)
		}
	}
	return out
}

// --- The Detection Rules page ---

// SiemRuleRow is one rule on the page, as it stands for the workspace.
type SiemRuleRow struct {
	SiemDetectionRule
	SourceLabel string         `json:"source_label"`
	Enabled     bool           `json:"enabled"`
	State       *SiemRuleState `json:"state,omitempty"`
	OpenSignals int            `json:"open_signals"`
	Signals24h  int            `json:"signals_24h"`
}

// SiemRulesPage is Security › Detection rules.
type SiemRulesPage struct {
	Workspace   Workspace     `json:"workspace"`
	GeneratedAt time.Time     `json:"generated_at"`
	CanEdit     bool          `json:"can_edit"`
	Sources     []SiemSource  `json:"sources"`
	Tactics     []string      `json:"tactics"`
	Windows     []int         `json:"windows"`
	Rules       []SiemRuleRow `json:"rules"`
	// AgentRules are what the agents watch for on their own.
	AgentRules []SiemAgentRuleRow `json:"agent_rules"`
}

// SiemAgentRuleRow is a rule of the agent and what it found here.
type SiemAgentRuleRow struct {
	SiemRule
	OpenSignals int `json:"open_signals"`
	Signals24h  int `json:"signals_24h"`
}

// BuildSiemRulesPage puts the built-in rules and the workspace's own together.
func BuildSiemRulesPage(w Workspace, custom []SiemDetectionRule, list []SiemRuleSetting, states map[string]SiemRuleState,
	counts map[string]SiemRuleCount, canEdit bool, now time.Time) SiemRulesPage {
	settings := siemSettingsOf(list)
	page := SiemRulesPage{Workspace: w, GeneratedAt: now.UTC(), CanEdit: canEdit, Sources: SiemSources(), Tactics: siemTactics,
		Windows: siemWindows, Rules: []SiemRuleRow{}, AgentRules: []SiemAgentRuleRow{}}
	for _, rule := range SiemRules {
		page.AgentRules = append(page.AgentRules, SiemAgentRuleRow{SiemRule: rule, OpenSignals: counts[rule.ID].Open, Signals24h: counts[rule.ID].Recent})
	}
	for _, rule := range append(SiemBuiltinRules(), custom...) {
		rule := rule
		row := SiemRuleRow{SiemDetectionRule: rule, Enabled: settings.enabled(&rule, w.Cluster, w.Project),
			OpenSignals: counts[rule.ID].Open, Signals24h: counts[rule.ID].Recent}
		if src, ok := siemSourceOf(rule.Source); ok {
			row.SourceLabel = src.Label
		}
		if st, ok := states[rule.ID]; ok {
			st := st
			row.State = &st
		}
		if row.Check == nil {
			row.Check = []string{}
		}
		if row.Contain == nil {
			row.Contain = []string{}
		}
		page.Rules = append(page.Rules, row)
	}
	return page
}

// SiemRuleCatalog explains every rule a signal can name: the agent's, the
// built-in detection rules and the workspace's own.
func SiemRuleCatalog(custom []SiemDetectionRule) []SiemRule {
	out := append([]SiemRule{}, SiemRules...)
	for _, r := range siemBuiltinRules {
		out = append(out, r.SiemRule)
	}
	for _, r := range custom {
		out = append(out, r.SiemRule)
	}
	return out
}

// --- Testing a rule before it is saved ---

// SiemRuleTest is what a rule would have found over the last day (the last
// hour for application logs).
type SiemRuleTest struct {
	Range   string       `json:"range"`
	Windows int          `json:"windows"`
	Signals int          `json:"signals"`
	Matches float64      `json:"matches"`
	Targets []NameCount  `json:"targets"`
	Samples []SiemSample `json:"samples"`
	TookMS  int64        `json:"took_ms"`
}

// siemTestTimeout bounds a test; a search too broad to answer in it is refused.
const siemTestTimeout = 25 * time.Second

// TestSiemRule counts what a rule would have fired on in the workspace.
func (s *Service) TestSiemRule(ctx context.Context, w Workspace, namespaces []string, rule SiemDetectionRule) (*SiemRuleTest, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	return testSiemRuleWith(ctx, s.lt, s.now(), w, namespaces, rule)
}

func testSiemRuleWith(ctx context.Context, logs siemLogReader, now time.Time, w Workspace, namespaces []string, rule SiemDetectionRule) (*SiemRuleTest, error) {
	if err := rule.Normalize(); err != nil {
		return nil, err
	}
	src, _ := siemSourceOf(rule.Source)
	stream, err := rule.streamQuery(siemScope{Cluster: w.Cluster, Project: w.Project, Namespaces: namespaces})
	if err != nil {
		return nil, err
	}
	span, label := 24*time.Hour, "24h"
	if src.Heavy {
		span, label = time.Hour, "1h"
	}
	step := time.Duration(rule.Window) * time.Minute
	end := now.UTC().Truncate(time.Minute)
	start := end.Add(-span)
	began := time.Now()
	ctx, cancel := context.WithTimeout(ctx, siemTestTimeout)
	defer cancel()
	q := fmt.Sprintf("sum by (%s) (count_over_time(%s [%s]))", strings.Join(src.groupLabels(), ", "), stream, promDuration(step))
	series, err := logs.LokiMatrix(ctx, q, start.Add(step), end, step)
	if err != nil {
		return nil, err
	}
	out := &SiemRuleTest{Range: label, Targets: []NameCount{}, Samples: []SiemSample{}}
	type point struct {
		t  siemTarget
		at int64
	}
	perPoint := map[point]float64{}
	perTarget := map[string]float64{}
	for _, se := range series {
		t, ok := src.targetOf(se.Labels)
		if !ok {
			continue
		}
		name := t.Workload
		if t.Namespace != "" {
			name = t.Namespace + "/" + t.Workload
		}
		for _, p := range se.Points {
			perPoint[point{t, p.T}] += p.V
			perTarget[name] += p.V
			out.Matches += p.V
		}
	}
	windows, fired := map[int64]bool{}, map[siemTarget]bool{}
	for p, v := range perPoint {
		if v >= float64(rule.Threshold) {
			windows[p.at] = true
			fired[p.t] = true
		}
	}
	out.Windows, out.Signals = len(windows), len(fired)
	out.Targets = topCounts(perTarget)
	if len(out.Targets) > 10 {
		out.Targets = out.Targets[:10]
	}
	if out.Matches > 0 {
		streams, err := logs.LokiStreams(ctx, stream, start, end, siemSampleLines)
		if err == nil {
			for _, l := range linesOf(streams, siemSampleLines) {
				out.Samples = append(out.Samples, SiemSample{Time: l.Time, Pod: l.Labels["pod"], Node: l.Labels["node"], Line: clipLine(l.Line, siemLineN)})
			}
		}
	}
	sort.SliceStable(out.Samples, func(i, j int) bool { return out.Samples[i].Time.After(out.Samples[j].Time) })
	out.TookMS = time.Since(began).Milliseconds()
	return out, nil
}
