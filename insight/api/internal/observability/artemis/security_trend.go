package artemis

import (
	"context"
	"fmt"
	"math"
	"sort"
	"time"
)

// Security trend and SLA: how many critical and high vulnerabilities ran in
// the workspace over the range (from the matcher's own series, so the chart
// has history from before tracking began), and from the stored history
// (security_history.go) how old the open ones are, which are past their fix
// window and how long fixing took.

// SecurityPolicy is how many days a finding may stay open.
type SecurityPolicy struct {
	CriticalDays int `json:"critical_days"`
	HighDays     int `json:"high_days"`
	// KEVDays applies to a known exploited vulnerability of either severity.
	KEVDays int `json:"kev_days"`
}

// DefaultSecurityPolicy follows common practice (and CISA BOD 22-01's
// two weeks for known exploited vulnerabilities).
var DefaultSecurityPolicy = SecurityPolicy{CriticalDays: 30, HighDays: 90, KEVDays: 14}

// AgeBucket counts open findings of one age.
type AgeBucket struct {
	Label    string `json:"label"`
	Critical int    `json:"critical"`
	High     int    `json:"high"`
}

// AgedFinding is one open finding with its age and window.
type AgedFinding struct {
	TrackedFinding
	AgeDays     float64 `json:"age_days"`
	DueDays     int     `json:"due_days"`
	OverdueDays float64 `json:"overdue_days"`
	KEV         bool    `json:"kev"`
}

// SecurityTrendSeries is the metrics half: the chart and the workspace's namespaces.
type SecurityTrendSeries struct {
	Workspace   Workspace     `json:"workspace"`
	Range       string        `json:"range"`
	GeneratedAt time.Time     `json:"generated_at"`
	Open        []NamedSeries `json:"open"`
	Namespaces  []string      `json:"-"`
}

// SecurityTrend is the Security page's "Trend and SLA".
type SecurityTrend struct {
	SecurityTrendSeries
	Policy SecurityPolicy `json:"policy"`
	// TrackingSince is when this cluster's history began; nil until the
	// first pass. Estimated counts open findings dated from image start.
	TrackingSince *time.Time     `json:"tracking_since"`
	Estimated     int            `json:"estimated"`
	OpenNow       SeverityCounts `json:"open_now"`
	Overdue       SeverityCounts `json:"overdue"`
	OverdueKEV    int            `json:"overdue_kev"`
	// Decided counts open findings with a decision: not overdue, not counted.
	Decided int         `json:"decided"`
	Ages    []AgeBucket `json:"ages"`
	// New and Fixed count findings first seen and resolved within the range;
	// New leaves out findings dated by estimate (there before tracking began).
	New   SeverityCounts `json:"new"`
	Fixed SeverityCounts `json:"fixed"`
	// MeanDaysToFix per severity, over findings fixed in the range (nil without any).
	MeanDaysToFix map[string]*float64 `json:"mean_days_to_fix"`
	OldestOverdue []AgedFinding       `json:"oldest_overdue"`
	// OverdueByWorkload counts overdue findings per "namespace/workload",
	// for the Overview's riskiest workloads.
	OverdueByWorkload map[string]int `json:"-"`
}

const maxOldestOverdue = 10

// SecurityTrendOf is read through shared (shared.go).
func (s *Service) SecurityTrendOf(ctx context.Context, w Workspace, r Range) (*SecurityTrendSeries, error) {
	key := "security-trend|" + w.Key() + "|" + r.Key
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.securityTrendRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*SecurityTrendSeries), nil
}

func (s *Service) securityTrendRead(ctx context.Context, w Workspace, r Range) (*SecurityTrendSeries, error) {
	b := s.newBatch(ctx, r)
	for _, sev := range []string{"critical", "high"} {
		b.rangeQuery("open_"+sev, inNamespaces(w, fmt.Sprintf("sum by (cluster, namespace) (%s)", fromMatcher(fmt.Sprintf("kubescape_vulnerabilities_total_workload_%s%s", sev, nodeSelector(w))))))
	}
	b.instant("namespaces", namespaceScope(w))
	if err := b.wait(); err != nil {
		return nil, err
	}
	out := &SecurityTrendSeries{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), Open: []NamedSeries{}, Namespaces: []string{}}
	for _, sev := range []string{"critical", "high"} {
		total := map[int64]float64{}
		for _, series := range b.series["open_"+sev] {
			for _, p := range series.Points {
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
		out.Open = append(out.Open, NamedSeries{Name: sev, Points: points})
	}
	for _, sample := range b.samples["namespaces"] {
		if ns := sample.Labels["namespace"]; ns != "" {
			out.Namespaces = append(out.Namespaces, ns)
		}
	}
	sort.Strings(out.Namespaces)
	return out, nil
}

// BuildSecurityTrend joins the chart with the stored history. kev names the
// known exploited vulnerabilities (any id, or the CVE inside it).
func BuildSecurityTrend(series *SecurityTrendSeries, from, now time.Time, policy SecurityPolicy, open, resolved []TrackedFinding, since *time.Time, kev map[string]bool, states map[string]FindingState) *SecurityTrend {
	out := &SecurityTrend{SecurityTrendSeries: *series, Policy: policy, TrackingSince: since, MeanDaysToFix: map[string]*float64{"critical": nil, "high": nil},
		OldestOverdue: []AgedFinding{}, OverdueByWorkload: map[string]int{}}
	out.Ages = []AgeBucket{{Label: "Under 7 days"}, {Label: "7 to 30 days"}, {Label: "30 to 90 days"}, {Label: "Over 90 days"}}
	isKEV := func(id string) bool { return kev[id] || kev[CVEOf(id)] }
	count := func(c *SeverityCounts, sev string) {
		switch sev {
		case "critical":
			c.Critical++
		case "high":
			c.High++
		}
	}
	overdue := []AgedFinding{}
	for _, f := range open {
		if st, ok := states[FindingKey("vuln", f.Namespace, f.Workload, f.Vuln)]; ok && st.Status != "open" {
			out.Decided++
			continue
		}
		if f.Estimated {
			out.Estimated++
		}
		count(&out.OpenNow, f.Severity)
		// An estimated date says when the image started, not when the
		// finding appeared: it was already there when tracking began.
		if !f.Estimated && !f.FirstSeen.Before(from) {
			count(&out.New, f.Severity)
		}
		age := now.Sub(f.FirstSeen).Hours() / 24
		bucket := 3
		switch {
		case age < 7:
			bucket = 0
		case age < 30:
			bucket = 1
		case age < 90:
			bucket = 2
		}
		if f.Severity == "critical" {
			out.Ages[bucket].Critical++
		} else {
			out.Ages[bucket].High++
		}
		a := AgedFinding{TrackedFinding: f, AgeDays: math.Round(age*10) / 10, KEV: isKEV(f.Vuln)}
		a.DueDays = policy.HighDays
		if f.Severity == "critical" {
			a.DueDays = policy.CriticalDays
		}
		if a.KEV && policy.KEVDays < a.DueDays {
			a.DueDays = policy.KEVDays
		}
		if age > float64(a.DueDays) {
			a.OverdueDays = math.Round((age-float64(a.DueDays))*10) / 10
			count(&out.Overdue, f.Severity)
			out.OverdueByWorkload[f.Namespace+"/"+f.Workload]++
			if a.KEV {
				out.OverdueKEV++
			}
			overdue = append(overdue, a)
		}
	}
	sums := map[string]float64{}
	ns := map[string]int{}
	for _, f := range resolved {
		if f.ResolvedAt == nil || f.ResolvedAt.Before(from) {
			continue
		}
		count(&out.Fixed, f.Severity)
		if !f.Estimated && !f.FirstSeen.Before(from) {
			count(&out.New, f.Severity)
		}
		sums[f.Severity] += f.ResolvedAt.Sub(f.FirstSeen).Hours() / 24
		ns[f.Severity]++
	}
	for sev, n := range ns {
		v := math.Round(sums[sev]/float64(n)*10) / 10
		out.MeanDaysToFix[sev] = &v
	}
	sort.Slice(overdue, func(i, j int) bool {
		a, b := overdue[i], overdue[j]
		if a.KEV != b.KEV {
			return a.KEV
		}
		if a.OverdueDays != b.OverdueDays {
			return a.OverdueDays > b.OverdueDays
		}
		return a.key() < b.key()
	})
	if len(overdue) > maxOldestOverdue {
		overdue = overdue[:maxOldestOverdue]
	}
	out.OldestOverdue = overdue
	return out
}
