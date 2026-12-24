package artemis

import (
	"context"
	"fmt"
	"math"
	"sort"
	"strconv"
	"strings"
	"time"
)

// Security › Overview (security improvement, phase 3): what to do first in a
// workspace, on one page. The handler reads the other Security views'
// answers and hands them to BuildSecurityOverview, so the Overview and the
// views never disagree; a part that cannot be read leaves the rest standing
// and is named in Missing. Its only read of its own is the trend
// (SecurityOverviewTrendOf).

// OverviewSource is how fresh one security source is.
type OverviewSource struct {
	Name  string `json:"name"`
	Label string `json:"label"`
	// State is ok, stale, stopped or off (never reported).
	State string     `json:"state"`
	At    *time.Time `json:"at"`
	Note  string     `json:"note"`
}

// Source states, best first.
const (
	SourceOK      = "ok"
	SourceStale   = "stale"
	SourceStopped = "stopped"
	SourceOff     = "off"
)

// OverviewAction is one thing to do, and why it comes first.
type OverviewAction struct {
	// Kind is kev, signal, misconfig, overdue, cluster or decision.
	Kind     string `json:"kind"`
	Severity string `json:"severity"`
	Title    string `json:"title"`
	Detail   string `json:"detail"`
	// Namespace and Workload are where it is, when it is in one workload.
	Namespace    string `json:"namespace,omitempty"`
	Workload     string `json:"workload,omitempty"`
	WorkloadKind string `json:"workload_kind,omitempty"`
	// Target is what the item opens in its view: a CVE id, a signal id, a
	// finding key, a decision key.
	Target string `json:"target,omitempty"`
	// View is the Security view the item belongs to: vulnerabilities,
	// misconfigurations, cluster, threats, signals or decisions.
	View    string   `json:"view"`
	Exposed string   `json:"exposed,omitempty"`
	Reasons []string `json:"reasons"`

	rank  int
	score float64
	key   string
}

// RiskyWorkload is one workload by how much of what matters it carries.
type RiskyWorkload struct {
	Namespace string  `json:"namespace"`
	Workload  string  `json:"workload"`
	Kind      string  `json:"kind"`
	Score     float64 `json:"score"`
	// Parts is what the score is made of, exposure included.
	Parts   RiskParts `json:"parts"`
	Reasons []string  `json:"reasons"`
	Exposed string    `json:"exposed"`
	// KnownExploited counts distinct known exploited vulnerabilities (CISA
	// KEV) in its images; Fixable its critical ones with a published fix.
	KnownExploited int            `json:"known_exploited"`
	Fixable        int            `json:"fixable"`
	Misconfigs     SeverityCounts `json:"misconfigurations"`
	Signals        int            `json:"signals"`
	Overdue        int            `json:"overdue"`
}

// RiskParts splits a workload's score by what it comes from.
type RiskParts struct {
	KnownExploited float64 `json:"known_exploited"`
	Fixable        float64 `json:"fixable"`
	Checks         float64 `json:"checks"`
	Signals        float64 `json:"signals"`
	Overdue        float64 `json:"overdue"`
}

// OverviewTotals are the Overview's headline counts; each leaves out what
// has a decision.
type OverviewTotals struct {
	// KnownExploited and Critical/High count distinct vulnerabilities in
	// the workspace's running images; ExposedKnownExploited those of them on
	// a workload reached from outside.
	KnownExploited        int `json:"known_exploited"`
	ExposedKnownExploited int `json:"exposed_known_exploited"`
	Critical              int `json:"critical"`
	High                  int `json:"high"`
	// MisconfigHigh counts critical and high failed checks on workloads;
	// ClusterHigh those on cluster-wide objects, Kubernetes' own left out.
	MisconfigHigh     int `json:"misconfig_high"`
	ClusterHigh       int `json:"cluster_high"`
	OpenSignals       int `json:"open_signals"`
	Overdue           int `json:"overdue"`
	ExpiringDecisions int `json:"expiring_decisions"`
}

// OverviewTrend is the Overview's charts over the range.
type OverviewTrend struct {
	Vulnerabilities []NamedSeries `json:"vulnerabilities"`
	Misconfigs      []NamedSeries `json:"misconfigurations"`
	Detections      []NamedSeries `json:"detections"`
}

// SecurityOverview is the Security page's Overview.
type SecurityOverview struct {
	Workspace   Workspace        `json:"workspace"`
	Range       string           `json:"range"`
	GeneratedAt time.Time        `json:"generated_at"`
	Sources     []OverviewSource `json:"sources"`
	Totals      OverviewTotals   `json:"totals"`
	Actions     []OverviewAction `json:"actions"`
	// MoreActions counts what to do past the list.
	MoreActions int             `json:"more_actions"`
	Workloads   []RiskyWorkload `json:"workloads"`
	Trend       OverviewTrend   `json:"trend"`
	// Missing names the parts that could not be read.
	Missing   []string `json:"missing"`
	CanTriage bool     `json:"can_triage"`
	CanSiem   bool     `json:"can_siem"`
}

// OverviewInput is what the Overview is built from. Only Security is
// needed; a nil part counts as unknown, not as nothing to do.
type OverviewInput struct {
	Workspace  Workspace
	Range      string
	Now        time.Time
	Security   *Security
	Inventory  *SecurityInventory
	Exploits   map[string]Exploitability
	Exposure   map[string]string
	Priorities *SecurityPriorities
	Trend      *SecurityTrend
	Extra      *SecurityOverviewTrend
	Checks     *PostureFailures
	Cluster    []ClusterFinding
	// Siem is read only for a caller who may see security signals.
	SiemVisible bool
	Siem        []SiemSignal
	SiemUntil   *time.Time
	Decisions   []FindingDecision
	States      map[string]FindingState
	Missing     []string
}

const (
	maxOverviewActions = 10
	// overviewPerRank keeps one kind from filling the list on its own: each
	// rank first gets this many places, then the rest fill in rank order.
	overviewPerRank   = 3
	maxRiskyWorkloads = 10
	// decisionsExpiring is how soon an accepted risk's end makes it a thing to do.
	decisionsExpiring = 14 * 24 * time.Hour
)

// Ranks of the Overview's things to do, most urgent first.
const (
	rankKEVExposed = iota
	rankSignal
	rankKEV
	rankMisconfigExposed
	rankOverdue
	rankCluster
	rankDecision
)

// BuildSecurityOverview ranks what to do first in the workspace.
func BuildSecurityOverview(in OverviewInput) *SecurityOverview {
	out := &SecurityOverview{Workspace: in.Workspace, Range: in.Range, GeneratedAt: in.Now.UTC(), Sources: []OverviewSource{},
		Actions: []OverviewAction{}, Workloads: []RiskyWorkload{}, Missing: append([]string{}, in.Missing...), CanSiem: in.SiemVisible,
		Trend: OverviewTrend{Vulnerabilities: []NamedSeries{}, Misconfigs: []NamedSeries{}, Detections: []NamedSeries{}}}
	if in.States == nil {
		in.States = map[string]FindingState{}
	}
	// Without the catalogue no vulnerability ranks as known exploited, which
	// must not read as "none is".
	if in.Priorities != nil && in.Priorities.Sources["kev"] == "unavailable" {
		out.Missing = append(out.Missing, "kev")
	}
	if in.Security != nil {
		// Scans are judged as of when they were read. The first answer after
		// a while is one kept for hours, shown while a newer one is read
		// (shared.go): by the clock, every scan in it would have stopped.
		read := in.Now
		if at := in.Security.GeneratedAt; !at.IsZero() && at.Before(read) {
			read = at
		}
		out.Sources = overviewSources(in.Security.Scanners, read, in.Now, in.SiemVisible, in.SiemUntil)
		out.CanTriage = in.Security.CanTriage
	}
	// The charts stay lists ([] in JSON, never null) whatever a part holds.
	if in.Trend != nil {
		out.Trend.Vulnerabilities = append(out.Trend.Vulnerabilities, in.Trend.Open...)
		out.Totals.Overdue = in.Trend.Overdue.Critical + in.Trend.Overdue.High
	}
	if in.Extra != nil {
		out.Trend.Misconfigs = append(out.Trend.Misconfigs, in.Extra.Misconfigs...)
		out.Trend.Detections = append(out.Trend.Detections, in.Extra.Detections...)
	}
	all := overviewActions(in)
	sortActions(all)
	used := make([]bool, len(all))
	perRank := map[int]int{}
	for i, a := range all {
		if len(out.Actions) == maxOverviewActions {
			break
		}
		if perRank[a.rank] < overviewPerRank {
			out.Actions = append(out.Actions, a)
			used[i] = true
			perRank[a.rank]++
		}
	}
	for i, a := range all {
		if len(out.Actions) == maxOverviewActions {
			break
		}
		if !used[i] {
			out.Actions = append(out.Actions, a)
		}
	}
	sortActions(out.Actions)
	out.MoreActions = len(all) - len(out.Actions)
	out.Workloads = riskyWorkloads(in, &out.Totals)
	for _, f := range in.Cluster {
		if !f.Default && open(f.State) && highOrWorse(f.Severity) {
			out.Totals.ClusterHigh++
		}
	}
	for _, d := range in.Decisions {
		if expiring(d, in.Now) {
			out.Totals.ExpiringDecisions++
		}
	}
	return out
}

func sortActions(list []OverviewAction) {
	sort.SliceStable(list, func(i, j int) bool {
		a, b := list[i], list[j]
		if a.rank != b.rank {
			return a.rank < b.rank
		}
		if a.score != b.score {
			return a.score > b.score
		}
		return a.key < b.key
	})
}

func open(st *FindingState) bool { return st == nil || st.Status == "open" }

func highOrWorse(severity string) bool { return severity == "critical" || severity == "high" }

func expiring(d FindingDecision, now time.Time) bool {
	return d.Status == "accepted" && d.ExpiresAt != nil && d.ExpiresAt.Sub(now) <= decisionsExpiring
}

// exposureRank orders how a workload is reached: the internet before an ingress.
func exposureRank(exposed string) int {
	switch exposed {
	case ExposedInternet:
		return 2
	case ExposedIngress:
		return 1
	}
	return 0
}

func exposureReason(exposed string) string {
	switch exposed {
	case ExposedInternet:
		return "Reachable from the internet"
	case ExposedIngress:
		return "Behind an ingress"
	}
	return ""
}

func plural(n int, word string) string {
	if n == 1 {
		return "1 " + word
	}
	return fmt.Sprintf("%d %ss", n, word)
}

// agoText says how long ago t was, roughly.
func agoText(now, t time.Time) string {
	d := now.Sub(t)
	switch {
	case d < time.Minute:
		return "just now"
	case d < time.Hour:
		return plural(int(d.Minutes()), "minute") + " ago"
	case d < 48*time.Hour:
		return plural(int(d.Hours()), "hour") + " ago"
	}
	return plural(int(d.Hours()/24), "day") + " ago"
}

func daysText(days float64) string { return plural(int(math.Round(days)), "day") }

// overviewSources says how fresh each source is: the scans when read, the
// signals now. The cluster agent scans posture every 5 minutes; the hub's CVE
// matcher runs every few minutes and its feeds update every few hours; the
// SIEM reads detections every minute.
func overviewSources(sc ScannerStatus, read, now time.Time, siemVisible bool, siemUntil *time.Time) []OverviewSource {
	posture := OverviewSource{Name: "posture", Label: "Configuration checks", At: sc.PostureAt}
	switch {
	case sc.PostureAt == nil:
		posture.State, posture.Note = SourceOff, "This cluster's agent has not sent a posture scan."
	case read.Sub(*sc.PostureAt) > 2*time.Hour:
		posture.State, posture.Note = SourceStopped, "The last posture scan was "+agoText(read, *sc.PostureAt)+"."
	case read.Sub(*sc.PostureAt) > 30*time.Minute:
		posture.State, posture.Note = SourceStale, "The last posture scan was "+agoText(read, *sc.PostureAt)+"."
	default:
		posture.State, posture.Note = SourceOK, "Scanned "+agoText(read, *sc.PostureAt)+"."
	}
	at := sc.MatchedAt
	if at == nil {
		at = sc.LastMatchAt
	}
	vulns := OverviewSource{Name: "vulnerabilities", Label: "Image vulnerabilities", At: at}
	switch {
	case at == nil:
		vulns.State, vulns.Note = SourceOff, "The hub's CVE matcher has not matched this workspace's images."
	case read.Sub(*at) > 2*time.Hour:
		vulns.State, vulns.Note = SourceStopped, "The hub's CVE matcher last ran "+agoText(read, *at)+": image vulnerabilities are out of date."
	case sc.VulnDBAt != nil && read.Sub(*sc.VulnDBAt) > 6*time.Hour:
		vulns.State, vulns.Note = SourceStale, "A vulnerability feed last updated "+agoText(read, *sc.VulnDBAt)+": new CVEs may be missing."
	default:
		vulns.State, vulns.Note = SourceOK, fmt.Sprintf("%d of %d running images matched.", sc.Images, sc.Running)
	}
	threat := OverviewSource{Name: "threat", Label: "Runtime threat detection"}
	switch {
	case !sc.Threat:
		threat.State, threat.Note = SourceOff, "Threat detection is not reporting for this workspace."
	case sc.ThreatLearning > 0:
		threat.State, threat.Note = SourceOK, fmt.Sprintf("Watching %s; %s still learning their usual programs.", plural(sc.ThreatWatching, "workload"), plural(sc.ThreatLearning, "workload"))
	default:
		threat.State, threat.Note = SourceOK, "Watching "+plural(sc.ThreatWatching, "workload")+"."
	}
	out := []OverviewSource{posture, vulns, threat}
	if siemVisible {
		sig := OverviewSource{Name: "signals", Label: "Security signals", At: siemUntil}
		switch {
		case siemUntil == nil:
			sig.State, sig.Note = SourceOff, "No detection has been read into signals yet."
		case now.Sub(*siemUntil) > 2*time.Hour:
			sig.State, sig.Note = SourceStopped, "Detections were last read "+agoText(now, *siemUntil)+"."
		case now.Sub(*siemUntil) > 15*time.Minute:
			sig.State, sig.Note = SourceStale, "Detections were last read "+agoText(now, *siemUntil)+"."
		default:
			sig.State, sig.Note = SourceOK, "Detections read "+agoText(now, *siemUntil)+"."
		}
		out = append(out, sig)
	}
	return out
}

func overviewActions(in OverviewInput) []OverviewAction {
	all := []OverviewAction{}
	// Known exploited vulnerabilities, from Fix first (ranked, decided workloads out).
	kevAt := map[string]int{}
	if in.Priorities != nil {
		for _, v := range in.Priorities.FixFirst {
			if v.KEV == nil || len(v.Workloads) == 0 {
				continue
			}
			first := v.Workloads[0]
			for _, p := range v.Workloads {
				if exposureRank(in.Exposure[p.Namespace+"/"+p.Workload]) > exposureRank(in.Exposure[first.Namespace+"/"+first.Workload]) {
					first = p
				}
			}
			workloads := distinctWorkloads(v.Workloads)
			fix := "no fix is published yet"
			if v.Fixed != "" {
				fix = fmt.Sprintf("upgrade %s %s to %s", v.Package, v.Version, v.Fixed)
			}
			a := OverviewAction{Kind: "kev", Severity: v.Severity, Title: fmt.Sprintf("Patch %s in %s", v.ID, v.Package),
				Detail:    fmt.Sprintf("Known to be exploited, in %s: %s.", plural(workloads, "workload"), fix),
				Namespace: first.Namespace, Workload: first.Workload, WorkloadKind: first.WorkloadKind, Target: v.ID, View: "vulnerabilities",
				Exposed: v.Exposed, Reasons: append([]string{}, v.Reasons...), rank: rankKEV, score: v.Score, key: v.ID}
			if v.Exposed != "" {
				a.rank = rankKEVExposed
			}
			kevAt[v.ID] = len(all)
			all = append(all, a)
		}
	}
	// Open critical and high signals: the SIEM's for a caller who sees
	// them, else the Security page's threat signals.
	if in.SiemVisible {
		for _, sig := range in.Siem {
			if sig.Status == "closed" || (sig.SuppressedUntil != nil && sig.SuppressedUntil.After(in.Now)) || !highOrWorse(sig.Severity) {
				continue
			}
			title := sig.Title
			if title == "" {
				title = sig.Rule
			}
			reasons := []string{}
			if sig.TechniqueID != "" {
				reasons = append(reasons, strings.TrimSpace(sig.TechniqueID+" "+sig.Technique))
			}
			status := "Not looked at yet"
			if sig.Status == "review" {
				status = "In review"
				if sig.Assignee != "" {
					status += " by " + sig.Assignee
				}
			}
			reasons = append(reasons, status)
			exposed := in.Exposure[sig.Namespace+"/"+sig.Workload]
			if r := exposureReason(exposed); r != "" {
				reasons = append(reasons, r)
			}
			all = append(all, OverviewAction{Kind: "signal", Severity: sig.Severity, Title: title,
				Detail:    fmt.Sprintf("%s, the last %s.", plural(int(sig.Matches), "detection"), agoText(in.Now, sig.LastSeen)),
				Namespace: sig.Namespace, Workload: sig.Workload, Target: strconv.FormatInt(sig.ID, 10), View: "signals", Exposed: exposed,
				Reasons: reasons, rank: rankSignal, score: float64(3-rankOf(sig.Severity))*1e9 + float64(sig.Matches), key: strconv.FormatInt(sig.ID, 10)})
		}
	} else if in.Security != nil {
		for _, sig := range in.Security.Signals {
			if !open(sig.State) || !highOrWorse(sig.Severity) {
				continue
			}
			title := sig.Title
			if title == "" {
				title = sig.Rule
			}
			exposed := in.Exposure[sig.Namespace+"/"+sig.Workload]
			reasons := []string{"No decision yet"}
			if r := exposureReason(exposed); r != "" {
				reasons = append(reasons, r)
			}
			all = append(all, OverviewAction{Kind: "signal", Severity: sig.Severity, Title: title,
				Detail:    fmt.Sprintf("%s in this range.", plural(int(math.Round(sig.Count)), "detection")),
				Namespace: sig.Namespace, Workload: sig.Workload, Target: sig.Key, View: "threats", Exposed: exposed,
				Reasons: reasons, rank: rankSignal, score: float64(3-rankOf(sig.Severity))*1e9 + sig.Count, key: sig.Key})
		}
	}
	// Critical and high checks failed by a workload reached from outside.
	if in.Checks != nil && len(in.Exposure) > 0 {
		type failing struct {
			namespace, workload, kind, worst string
			controls                         []string
			critical, high                   int
		}
		by := map[string]*failing{}
		for _, f := range in.Checks.Failures {
			if f.Namespace == "" || !highOrWorse(f.Severity) || decidedOn(in.States, f.Key()) || in.Exposure[f.Namespace+"/"+f.Workload] == "" {
				continue
			}
			k := f.Namespace + "/" + f.Workload
			w := by[k]
			if w == nil {
				w = &failing{namespace: f.Namespace, workload: f.Workload, kind: f.Kind, worst: f.Severity}
				by[k] = w
			}
			if !contains(w.controls, f.Control) {
				w.controls = append(w.controls, f.Control)
				if f.Severity == "critical" {
					w.critical++
					w.worst = "critical"
				} else {
					w.high++
				}
			}
		}
		for k, w := range by {
			sort.Slice(w.controls, func(i, j int) bool {
				a, b := w.controls[i], w.controls[j]
				if ra, rb := rankOf(controlSeverity(in.Checks, k, a)), rankOf(controlSeverity(in.Checks, k, b)); ra != rb {
					return ra < rb
				}
				return a < b
			})
			names := []string{}
			for _, c := range w.controls {
				if len(names) == 3 {
					break
				}
				if t := in.Checks.Titles[c]; t != "" {
					names = append(names, t)
				} else {
					names = append(names, c)
				}
			}
			more := ""
			if len(w.controls) > len(names) {
				more = fmt.Sprintf(" and %d more", len(w.controls)-len(names))
			}
			exposed := in.Exposure[k]
			reasons := []string{exposureReason(exposed)}
			reasons = append(reasons, w.controls[:min(3, len(w.controls))]...)
			all = append(all, OverviewAction{Kind: "misconfig", Severity: w.worst, Title: "Harden " + w.workload,
				Detail:    fmt.Sprintf("Fails %s: %s%s.", plural(len(w.controls), "critical or high check"), strings.Join(names, "; "), more),
				Namespace: w.namespace, Workload: w.workload, WorkloadKind: w.kind, Target: k, View: "misconfigurations", Exposed: exposed,
				Reasons: reasons, rank: rankMisconfigExposed, score: float64(exposureRank(exposed))*100 + float64(10*w.critical+3*w.high), key: k})
		}
	}
	// Critical (or known exploited) findings past their fix window; one
	// already listed as known exploited gains the reason instead.
	if in.Trend != nil {
		for _, f := range in.Trend.OldestOverdue {
			if f.Severity != "critical" && !f.KEV {
				continue
			}
			if i, ok := kevAt[f.Vuln]; ok {
				if r := "Past its fix window"; !contains(all[i].Reasons, r) {
					all[i].Reasons = append(all[i].Reasons, r)
				}
				continue
			}
			reasons := []string{}
			if f.KEV {
				reasons = append(reasons, "Known exploited (CISA KEV)")
			}
			if f.Fixed != "" {
				reasons = append(reasons, "Fix available")
			}
			key := f.Namespace + "|" + f.Workload + "|" + f.Vuln
			all = append(all, OverviewAction{Kind: "overdue", Severity: f.Severity, Title: fmt.Sprintf("%s is %s past its fix window", f.Vuln, daysText(f.OverdueDays)),
				Detail:    fmt.Sprintf("Open for %s in %s; %s findings are due within %s.", daysText(f.AgeDays), f.Workload, f.Severity, plural(f.DueDays, "day")),
				Namespace: f.Namespace, Workload: f.Workload, Target: f.Vuln, View: "vulnerabilities", Reasons: reasons,
				rank: rankOverdue, score: f.OverdueDays, key: key})
		}
	}
	// Cluster-wide objects failing a critical or high check (Kubernetes' own left out).
	for _, f := range in.Cluster {
		if f.Default || !open(f.State) || !highOrWorse(f.Severity) {
			continue
		}
		title := f.Title
		if title == "" {
			title = f.Control
		}
		all = append(all, OverviewAction{Kind: "cluster", Severity: f.Severity, Title: fmt.Sprintf("%s %s: %s", f.Kind, f.Object, title),
			Detail: f.Remediation, Target: f.Key, View: "cluster", Reasons: []string{"Cluster-wide", f.Control},
			rank: rankCluster, score: float64(3 - rankOf(f.Severity)), key: f.Key})
	}
	// Accepted risks that end soon.
	for _, d := range in.Decisions {
		if !expiring(d, in.Now) {
			continue
		}
		left := d.ExpiresAt.Sub(in.Now)
		when := "ended " + agoText(in.Now, *d.ExpiresAt)
		if left > 0 {
			when = "ends in " + daysText(math.Max(1, left.Hours()/24))
		}
		detail := "Renew it with a new reason, or fix the finding."
		if d.Reason != "" {
			detail = fmt.Sprintf("%q (%s). %s", d.Reason, d.UpdatedBy, detail)
		}
		all = append(all, OverviewAction{Kind: "decision", Severity: "info", Title: fmt.Sprintf("Accepted risk %s: %s", when, decisionSubject(d.Key)),
			Detail: detail, Target: d.Key, View: "decisions", Reasons: []string{"Accepted risk"}, rank: rankDecision, score: -left.Hours(), key: d.Key})
	}
	return all
}

// controlSeverity is the severity a workload ("namespace/workload") fails a control with.
func controlSeverity(p *PostureFailures, workload, control string) string {
	for _, f := range p.Failures {
		if f.Control == control && f.Namespace+"/"+f.Workload == workload {
			return f.Severity
		}
	}
	return ""
}

// decisionSubject says what a decision key (kind|namespace|workload|id) is about.
func decisionSubject(key string) string {
	parts := strings.SplitN(key, "|", 4)
	if len(parts) != 4 {
		return key
	}
	kind, namespace, workload, id := parts[0], parts[1], parts[2], parts[3]
	where := workload
	if namespace != "" {
		where = namespace + "/" + workload
	}
	switch kind {
	case "vuln":
		return id + " in " + where
	case "control":
		return id + " on " + where
	case "signal":
		return "signal " + id + " on " + where
	}
	return key
}

// riskyWorkloads weighs each workload by what it carries, and fills the
// vulnerability and check totals on the way.
func riskyWorkloads(in OverviewInput, totals *OverviewTotals) []RiskyWorkload {
	type acc struct {
		RiskyWorkload
		kev, fixable          map[string]bool
		signalsHigh, signalsN int
	}
	by := map[string]*acc{}
	get := func(namespace, workload, kind string) *acc {
		k := namespace + "/" + workload
		a := by[k]
		if a == nil {
			a = &acc{RiskyWorkload: RiskyWorkload{Namespace: namespace, Workload: workload, Reasons: []string{}}, kev: map[string]bool{}, fixable: map[string]bool{}}
			by[k] = a
		}
		if a.Kind == "" {
			a.Kind = kind
		}
		return a
	}
	if in.Inventory != nil {
		byImage := map[string][]ImagePlacement{}
		for _, p := range in.Inventory.Placements {
			byImage[p.ImageID] = append(byImage[p.ImageID], p)
		}
		kev, exposedKEV, critical, high := map[string]bool{}, map[string]bool{}, map[string]bool{}, map[string]bool{}
		for _, f := range in.Inventory.Vulns {
			x, ok := in.Exploits[f.ID]
			if !ok {
				x = in.Exploits[CVEOf(f.ID)]
			}
			for _, p := range byImage[f.ImageID] {
				if p.Namespace == "" || suppressed(in.States, p, f.ID) {
					continue
				}
				a := get(p.Namespace, p.Workload, p.WorkloadKind)
				switch f.Severity {
				case "critical":
					critical[f.ID] = true
					if f.Fixed != "" {
						a.fixable[f.ID] = true
					}
				case "high":
					high[f.ID] = true
				}
				if x.KEV != nil {
					a.kev[f.ID] = true
					kev[f.ID] = true
					if in.Exposure[p.Namespace+"/"+p.Workload] != "" {
						exposedKEV[f.ID] = true
					}
				}
			}
		}
		totals.KnownExploited, totals.ExposedKnownExploited, totals.Critical, totals.High = len(kev), len(exposedKEV), len(critical), len(high)
	}
	if in.Checks != nil {
		for _, f := range in.Checks.Failures {
			if f.Namespace == "" || decidedOn(in.States, f.Key()) {
				continue
			}
			get(f.Namespace, f.Workload, f.Kind).Misconfigs.add(f.Severity, 1)
			if highOrWorse(f.Severity) {
				totals.MisconfigHigh++
			}
		}
	}
	countSignal := func(namespace, workload, severity string) {
		totals.OpenSignals++
		if namespace == "" || workload == "" {
			return
		}
		a := get(namespace, workload, "")
		a.Signals++
		if highOrWorse(severity) {
			a.signalsHigh++
		} else {
			a.signalsN++
		}
	}
	if in.SiemVisible {
		for _, sig := range in.Siem {
			if sig.Status != "closed" && (sig.SuppressedUntil == nil || !sig.SuppressedUntil.After(in.Now)) {
				countSignal(sig.Namespace, sig.Workload, sig.Severity)
			}
		}
	} else if in.Security != nil {
		for _, sig := range in.Security.Signals {
			if open(sig.State) {
				countSignal(sig.Namespace, sig.Workload, sig.Severity)
			}
		}
	}
	if in.Trend != nil {
		for k, n := range in.Trend.OverdueByWorkload {
			if namespace, workload, ok := strings.Cut(k, "/"); ok {
				get(namespace, workload, "").Overdue = n
			}
		}
	}
	out := []RiskyWorkload{}
	for k, a := range by {
		w := a.RiskyWorkload
		w.KnownExploited, w.Fixable, w.Exposed = len(a.kev), len(a.fixable), in.Exposure[k]
		weight := 1.0
		switch w.Exposed {
		case ExposedInternet:
			weight = 1.5
		case ExposedIngress:
			weight = 1.25
		}
		upTo := func(n, most int) float64 { return weight * math.Min(float64(n), float64(most)) }
		w.Parts = RiskParts{
			KnownExploited: 30 * upTo(w.KnownExploited, 3),
			Fixable:        4 * upTo(w.Fixable, 10),
			Checks:         8*upTo(w.Misconfigs.Critical, 5) + 2*upTo(w.Misconfigs.High, 10),
			Signals:        25*upTo(a.signalsHigh, 3) + 5*upTo(a.signalsN, 3),
			Overdue:        3 * upTo(w.Overdue, 10),
		}
		score := w.Parts.KnownExploited + w.Parts.Fixable + w.Parts.Checks + w.Parts.Signals + w.Parts.Overdue
		if score <= 0 {
			continue
		}
		w.Score = math.Round(score*10) / 10
		if w.KnownExploited > 0 {
			w.Reasons = append(w.Reasons, plural(w.KnownExploited, "known exploited CVE"))
		}
		if r := exposureReason(w.Exposed); r != "" {
			w.Reasons = append(w.Reasons, r)
		}
		if w.Signals > 0 {
			w.Reasons = append(w.Reasons, plural(w.Signals, "open signal"))
		}
		if w.Fixable > 0 {
			w.Reasons = append(w.Reasons, plural(w.Fixable, "critical CVE")+" with a fix")
		}
		if n := w.Misconfigs.Critical + w.Misconfigs.High; n > 0 {
			w.Reasons = append(w.Reasons, plural(n, "critical or high check"))
		}
		if w.Overdue > 0 {
			w.Reasons = append(w.Reasons, plural(w.Overdue, "overdue finding"))
		}
		out = append(out, w)
	}
	sort.Slice(out, func(i, j int) bool {
		a, b := out[i], out[j]
		if a.Score != b.Score {
			return a.Score > b.Score
		}
		if a.Namespace != b.Namespace {
			return a.Namespace < b.Namespace
		}
		return a.Workload < b.Workload
	})
	if len(out) > maxRiskyWorkloads {
		out = out[:maxRiskyWorkloads]
	}
	return out
}

// --- The Overview's own read: misconfigurations and detections over time ---

// SecurityOverviewTrend is what the Overview charts that no other view
// reads: open critical and high checks, and threat detections by severity.
type SecurityOverviewTrend struct {
	Misconfigs []NamedSeries `json:"misconfigurations"`
	Detections []NamedSeries `json:"detections"`
}

// SecurityOverviewTrendOf is read through shared (shared.go).
func (s *Service) SecurityOverviewTrendOf(ctx context.Context, w Workspace, r Range) (*SecurityOverviewTrend, error) {
	key := "security-overview-trend|" + w.Key() + "|" + r.Key
	value, err := s.sharedSlow(ctx, key, r, func(ctx context.Context) (any, error) { return s.securityOverviewTrendRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*SecurityOverviewTrend), nil
}

func (s *Service) securityOverviewTrendRead(ctx context.Context, w Workspace, r Range) (*SecurityOverviewTrend, error) {
	b := s.newBatch(ctx, r)
	for _, sev := range []string{"critical", "high"} {
		b.rangeQuery("misconfig_"+sev, inNamespaces(w, fmt.Sprintf(`sum by (cluster, namespace) (kubescape_controls_total_workload_%s%s)`, sev, nodeSelector(w, `namespace!=""`))))
	}
	b.rangeQuery("detections", inNamespaces(w, fmt.Sprintf("sum by (cluster, namespace, severity) (increase(artemis_threat_signals_total%s[%s]))", nodeSelector(w), promDuration(r.Step))))
	if err := b.wait(); err != nil {
		return nil, err
	}
	out := &SecurityOverviewTrend{Misconfigs: []NamedSeries{}, Detections: []NamedSeries{}}
	sum := func(series []Series, keep func(Series) bool) []Point {
		total := map[int64]float64{}
		for _, one := range series {
			if keep != nil && !keep(one) {
				continue
			}
			for _, p := range one.Points {
				if !math.IsNaN(p.V) {
					total[p.T] += p.V
				}
			}
		}
		points := make([]Point, 0, len(total))
		for t, v := range total {
			points = append(points, Point{T: t, V: math.Round(v)})
		}
		sort.Slice(points, func(i, j int) bool { return points[i].T < points[j].T })
		return points
	}
	for _, sev := range []string{"critical", "high"} {
		if points := sum(b.series["misconfig_"+sev], nil); len(points) > 0 {
			out.Misconfigs = append(out.Misconfigs, NamedSeries{Name: sev, Points: points})
		}
	}
	for _, sev := range severities {
		sev := sev
		if points := sum(b.series["detections"], func(one Series) bool { return one.Labels["severity"] == sev }); len(points) > 0 {
			out.Detections = append(out.Detections, NamedSeries{Name: sev, Points: points})
		}
	}
	return out, nil
}
