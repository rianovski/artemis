package artemis

import (
	"context"
	"fmt"
	"math"
	"regexp"
	"sort"
	"strings"
	"time"
)

// Security priorities: which critical and high vulnerabilities to fix first,
// and which images carry them. The severity counts on the Security page say
// how much there is; this says where to start. A vulnerability ranks higher
// when it is known to be exploited (CISA KEV), likely to be (FIRST EPSS),
// critical rather than high, fixable, and running in more workloads. Each
// row carries its reasons, so the order can be checked rather than trusted.

// SecurityInventory is the workspace's running images and their critical and
// high vulnerabilities, as the hub's matcher last wrote them.
type SecurityInventory struct {
	Workspace   Workspace
	GeneratedAt time.Time
	// Placements are the containers running an image, with the tag.
	Placements []ImagePlacement
	// Vulns are critical and high findings per image.
	Vulns []ImageFinding
	// Counts are every severity per image.
	Counts map[string]SeverityCounts
}

// ImagePlacement is one container running an image, with its deploy tag.
type ImagePlacement struct {
	Placement
	Tag string `json:"tag"`
}

// ImageFinding is one critical or high vulnerability in one image.
type ImageFinding struct {
	ImageID  string
	ID       string
	Package  string
	Version  string
	Fixed    string
	Severity string
}

// Exploitability is what the public feeds say about one vulnerability.
type Exploitability struct {
	KEV  *KEV  `json:"kev,omitempty"`
	EPSS *EPSS `json:"epss,omitempty"`
}

// PriorityVuln is one vulnerability to fix, across the images that carry it.
type PriorityVuln struct {
	ID       string `json:"id"`
	Severity string `json:"severity"`
	Package  string `json:"package"`
	// Version and Fixed come from one image, the one most workloads run, so
	// they are one distribution's pair; Fixed is empty when no fix is
	// published. OtherVersions counts other installed versions elsewhere.
	Version       string           `json:"version"`
	Fixed         string           `json:"fixed"`
	OtherVersions int              `json:"other_versions"`
	Images        int              `json:"images"`
	Workloads     []ImagePlacement `json:"workloads"`
	KEV           *KEV             `json:"kev,omitempty"`
	EPSS          *EPSS            `json:"epss,omitempty"`
	Score         float64          `json:"score"`
	Reasons       []string         `json:"reasons"`
	// Exposed is how the most reachable workload is reached from outside:
	// internet, ingress or "" (security_more.go).
	Exposed string `json:"exposed"`
}

// PackageUpgrade is one package to raise in an image and what it removes.
type PackageUpgrade struct {
	Package  string   `json:"package"`
	From     string   `json:"from"`
	To       string   `json:"to"`
	Fixes    int      `json:"fixes"`
	Severity string   `json:"severity"`
	IDs      []string `json:"ids"`
}

// ImageRisk is one image in the workspace: where it runs and what fixing it removes.
type ImageRisk struct {
	ImageID    string           `json:"image_id"`
	Tag        string           `json:"tag"`
	Containers []string         `json:"containers"`
	Workloads  []ImagePlacement `json:"workloads"`
	Counts     SeverityCounts   `json:"counts"`
	// Fixable counts critical and high findings with a published fix.
	Fixable  int              `json:"fixable"`
	Exploits int              `json:"known_exploited"`
	Upgrades []PackageUpgrade `json:"upgrades"`
	Score    float64          `json:"score"`
	Exposed  string           `json:"exposed"`
}

// SecurityPriorities is the Security page's "Fix first" and "Images".
type SecurityPriorities struct {
	Workspace   Workspace      `json:"workspace"`
	Range       string         `json:"range"`
	GeneratedAt time.Time      `json:"generated_at"`
	FixFirst    []PriorityVuln `json:"fix_first"`
	Images      []ImageRisk    `json:"images"`
	// Total counts distinct critical and high vulnerabilities still open;
	// Suppressed those every affected workload has a decision for.
	Total      int `json:"total"`
	Suppressed int `json:"suppressed"`
	// Sources says whether each feed answered: ok, partial or unavailable.
	Sources map[string]string `json:"sources"`
}

// maxFixFirst keeps "Fix first" to a list a team can act on this week.
const maxFixFirst = 15

// maxUpgrades is how many package upgrades an image row suggests.
const maxUpgrades = 5

// SecurityInventoryOf is read through shared (shared.go).
func (s *Service) SecurityInventoryOf(ctx context.Context, w Workspace, r Range) (*SecurityInventory, error) {
	key := "security-inventory|" + w.Key()
	value, err := s.sharedSlow(ctx, key, r, func(ctx context.Context) (any, error) { return s.securityInventoryRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*SecurityInventory), nil
}

func (s *Service) securityInventoryRead(ctx context.Context, w Workspace, r Range) (*SecurityInventory, error) {
	b := s.newBatch(ctx, r)
	running := inNamespaces(w, fmt.Sprintf("max by (cluster, namespace, workload, workload_kind, container, image_id, image_tag) (artemis_container_image_info%s)", nodeSelector(w)))
	images := "group by (image_id) (" + running + ")"
	b.instant("placements", running)
	b.instant("vulns", fmt.Sprintf("max by (image_id, vuln, package, version, fixed, severity) (%s * on (image_id) group_left () %s)", fromMatcher("artemis_image_vulnerability"), images))
	b.instant("counts", fmt.Sprintf("max by (image_id, severity) (%s * on (image_id) group_left () %s)", fromMatcher("artemis_image_vulnerabilities"), images))
	if err := b.wait(); err != nil {
		return nil, err
	}
	out := &SecurityInventory{Workspace: w, GeneratedAt: b.at.UTC(), Placements: []ImagePlacement{}, Vulns: []ImageFinding{}, Counts: map[string]SeverityCounts{}}
	seen := map[string]bool{}
	for _, sample := range b.samples["placements"] {
		l := sample.Labels
		p := ImagePlacement{Placement: Placement{Namespace: l["namespace"], Workload: l["workload"], WorkloadKind: l["workload_kind"], Container: l["container"], ImageID: l["image_id"]}, Tag: l["image_tag"]}
		k := p.Namespace + "|" + p.Workload + "|" + p.Container + "|" + p.ImageID
		if p.ImageID == "" || seen[k] {
			continue
		}
		seen[k] = true
		out.Placements = append(out.Placements, p)
	}
	seen = map[string]bool{}
	for _, sample := range b.samples["vulns"] {
		l := sample.Labels
		f := ImageFinding{ImageID: l["image_id"], ID: l["vuln"], Package: l["package"], Version: l["version"], Fixed: l["fixed"], Severity: l["severity"]}
		k := f.ImageID + "|" + f.ID + "|" + f.Package
		if f.ID == "" || seen[k] {
			continue
		}
		seen[k] = true
		out.Vulns = append(out.Vulns, f)
	}
	for _, sample := range b.samples["counts"] {
		c := out.Counts[sample.Labels["image_id"]]
		c.add(sample.Labels["severity"], sample.Value)
		out.Counts[sample.Labels["image_id"]] = c
	}
	return out, nil
}

var cveInID = regexp.MustCompile(`CVE-\d{4}-\d{4,7}`)

// CVEOf is the CVE an id names: itself, or one inside a distribution's id
// (DEBIAN-CVE-…, UBUNTU-CVE-…). Empty for GHSA, GO and the like.
func CVEOf(id string) string {
	return cveInID.FindString(id)
}

// VulnIDs lists the inventory's distinct vulnerability ids.
func (inv *SecurityInventory) VulnIDs() []string {
	seen := map[string]bool{}
	out := []string{}
	for _, v := range inv.Vulns {
		if !seen[v.ID] {
			seen[v.ID] = true
			out = append(out, v.ID)
		}
	}
	sort.Strings(out)
	return out
}

// VulnScore weighs one vulnerability; reasons say why, strongest first.
func VulnScore(severity, fixed string, workloads int, x Exploitability) (float64, []string) {
	return VulnScoreExposed(severity, fixed, workloads, x, "")
}

// VulnScoreExposed also weighs how the workloads are reached from outside:
// a workload taking traffic from the internet is the first one attacked.
func VulnScoreExposed(severity, fixed string, workloads int, x Exploitability, exposed string) (float64, []string) {
	score := 0.0
	reasons := []string{}
	if x.KEV != nil {
		score += 100
		reasons = append(reasons, "Known exploited (CISA KEV)")
		if strings.EqualFold(x.KEV.Ransomware, "known") {
			score += 20
			reasons = append(reasons, "Used by ransomware")
		}
	}
	if x.EPSS != nil {
		score += 60 * x.EPSS.Probability
		if x.EPSS.Probability >= 0.1 {
			reasons = append(reasons, fmt.Sprintf("EPSS %.0f%%", 100*x.EPSS.Probability))
		}
	}
	switch exposed {
	case ExposedInternet:
		score += 25
		reasons = append(reasons, "Reachable from the internet")
	case ExposedIngress:
		score += 12
		reasons = append(reasons, "Behind an ingress")
	}
	switch severity {
	case "critical":
		score += 40
	case "high":
		score += 25
	}
	if fixed != "" {
		score += 15
		reasons = append(reasons, "Fix available")
	} else {
		reasons = append(reasons, "No fix yet")
	}
	score += 2 * math.Min(float64(workloads), 10)
	if workloads > 1 {
		reasons = append(reasons, fmt.Sprintf("%d workloads", workloads))
	}
	return math.Round(score*10) / 10, reasons
}

// suppressed is true when a person decided about the finding on this workload.
func suppressed(states map[string]FindingState, p ImagePlacement, id string) bool {
	st, ok := states[FindingKey("vuln", p.Namespace, p.Workload, id)]
	return ok && st.Status != "open"
}

// RankSecurity builds "Fix first" and "Images" from the inventory, the
// public feeds' word on each vulnerability and the workspace's decisions.
// A workload with a decision on a vulnerability no longer counts for it.
func RankSecurity(inv *SecurityInventory, rangeKey string, exploits map[string]Exploitability, sources map[string]string, states map[string]FindingState) *SecurityPriorities {
	return RankSecurityExposed(inv, rangeKey, exploits, sources, states, nil)
}

// RankSecurityExposed ranks as RankSecurity, with each workload's exposure
// ("namespace/workload" → internet or ingress) raising what it runs.
func RankSecurityExposed(inv *SecurityInventory, rangeKey string, exploits map[string]Exploitability, sources map[string]string, states map[string]FindingState, exposure map[string]string) *SecurityPriorities {
	out := &SecurityPriorities{Workspace: inv.Workspace, Range: rangeKey, GeneratedAt: inv.GeneratedAt, FixFirst: []PriorityVuln{}, Images: []ImageRisk{}, Sources: map[string]string{}}
	for k, v := range sources {
		out.Sources[k] = v
	}
	byImage := map[string][]ImagePlacement{}
	for _, p := range inv.Placements {
		byImage[p.ImageID] = append(byImage[p.ImageID], p)
	}
	exploit := func(id string) Exploitability {
		if x, ok := exploits[id]; ok {
			return x
		}
		return exploits[CVEOf(id)]
	}

	// Fix first: one row per vulnerability across the images carrying it.
	type agg struct {
		row       PriorityVuln
		images    map[string]bool
		workloads map[string]ImagePlacement
		muted     int
		// pairs weighs each installed/fixed pair by the workloads running it.
		pairs    map[[3]string]int
		versions map[string]bool
	}
	vulns := map[string]*agg{}
	for _, f := range inv.Vulns {
		a := vulns[f.ID]
		if a == nil {
			a = &agg{row: PriorityVuln{ID: f.ID, Severity: f.Severity}, images: map[string]bool{}, workloads: map[string]ImagePlacement{}, pairs: map[[3]string]int{}, versions: map[string]bool{}}
			vulns[f.ID] = a
		}
		if rankOf(f.Severity) < rankOf(a.row.Severity) {
			a.row.Severity = f.Severity
		}
		a.versions[f.Package+"|"+f.Version] = true
		a.pairs[[3]string{f.Package, f.Version, f.Fixed}] += len(byImage[f.ImageID])
		for _, p := range byImage[f.ImageID] {
			if suppressed(states, p, f.ID) {
				a.muted++
				continue
			}
			a.images[f.ImageID] = true
			a.workloads[p.Namespace+"|"+p.Workload+"|"+p.Container] = p
		}
	}
	for _, a := range vulns {
		if len(a.workloads) == 0 {
			if a.muted > 0 {
				out.Suppressed++
			}
			continue
		}
		out.Total++
		row := a.row
		best := bestPair(a.pairs)
		row.Package, row.Version, row.Fixed = best[0], best[1], best[2]
		row.OtherVersions = len(a.versions) - 1
		row.Images = len(a.images)
		row.Workloads = make([]ImagePlacement, 0, len(a.workloads))
		for _, p := range a.workloads {
			row.Workloads = append(row.Workloads, p)
		}
		sort.Slice(row.Workloads, func(i, j int) bool {
			x, y := row.Workloads[i], row.Workloads[j]
			return x.Namespace+"/"+x.Workload+"/"+x.Container < y.Namespace+"/"+y.Workload+"/"+y.Container
		})
		x := exploit(row.ID)
		row.KEV, row.EPSS = x.KEV, x.EPSS
		row.Exposed = exposureOf(exposure, row.Workloads)
		row.Score, row.Reasons = VulnScoreExposed(row.Severity, row.Fixed, distinctWorkloads(row.Workloads), x, row.Exposed)
		out.FixFirst = append(out.FixFirst, row)
	}
	sort.Slice(out.FixFirst, func(i, j int) bool {
		a, b := out.FixFirst[i], out.FixFirst[j]
		if a.Score != b.Score {
			return a.Score > b.Score
		}
		return a.ID < b.ID
	})
	if len(out.FixFirst) > maxFixFirst {
		out.FixFirst = out.FixFirst[:maxFixFirst]
	}

	// Images: what upgrading each image's packages removes.
	findings := map[string][]ImageFinding{}
	for _, f := range inv.Vulns {
		findings[f.ImageID] = append(findings[f.ImageID], f)
	}
	for image, placements := range byImage {
		row := ImageRisk{ImageID: image, Containers: []string{}, Workloads: placements, Counts: inv.Counts[image], Upgrades: []PackageUpgrade{}}
		for _, p := range placements {
			if row.Tag == "" {
				row.Tag = p.Tag
			}
			if !contains(row.Containers, p.Container) {
				row.Containers = append(row.Containers, p.Container)
			}
		}
		sort.Strings(row.Containers)
		sort.Slice(row.Workloads, func(i, j int) bool {
			x, y := row.Workloads[i], row.Workloads[j]
			return x.Namespace+"/"+x.Workload+"/"+x.Container < y.Namespace+"/"+y.Workload+"/"+y.Container
		})
		upgrades := map[string]*PackageUpgrade{}
		spread := distinctWorkloads(placements)
		row.Exposed = exposureOf(exposure, placements)
		for _, f := range findings[image] {
			open := false
			for _, p := range placements {
				if !suppressed(states, p, f.ID) {
					open = true
					break
				}
			}
			if !open {
				continue
			}
			x := exploit(f.ID)
			score, _ := VulnScoreExposed(f.Severity, f.Fixed, spread, x, row.Exposed)
			row.Score += score
			if x.KEV != nil {
				row.Exploits++
			}
			if f.Fixed == "" {
				continue
			}
			row.Fixable++
			u := upgrades[f.Package]
			if u == nil {
				u = &PackageUpgrade{Package: f.Package, From: f.Version, To: f.Fixed, Severity: f.Severity, IDs: []string{}}
				upgrades[f.Package] = u
			}
			if compareVersions(f.Fixed, u.To) > 0 {
				u.To = f.Fixed
			}
			if rankOf(f.Severity) < rankOf(u.Severity) {
				u.Severity = f.Severity
			}
			if !contains(u.IDs, f.ID) {
				u.IDs = append(u.IDs, f.ID)
				u.Fixes++
			}
		}
		for _, u := range upgrades {
			sort.Strings(u.IDs)
			row.Upgrades = append(row.Upgrades, *u)
		}
		sort.Slice(row.Upgrades, func(i, j int) bool {
			a, b := row.Upgrades[i], row.Upgrades[j]
			if a.Fixes != b.Fixes {
				return a.Fixes > b.Fixes
			}
			if rankOf(a.Severity) != rankOf(b.Severity) {
				return rankOf(a.Severity) < rankOf(b.Severity)
			}
			return a.Package < b.Package
		})
		if len(row.Upgrades) > maxUpgrades {
			row.Upgrades = row.Upgrades[:maxUpgrades]
		}
		row.Score = math.Round(row.Score*10) / 10
		if row.Counts == (SeverityCounts{}) && row.Score == 0 {
			continue
		}
		out.Images = append(out.Images, row)
	}
	sort.Slice(out.Images, func(i, j int) bool {
		a, b := out.Images[i], out.Images[j]
		if a.Score != b.Score {
			return a.Score > b.Score
		}
		if a.Counts.Critical != b.Counts.Critical {
			return a.Counts.Critical > b.Counts.Critical
		}
		if a.Counts.High != b.Counts.High {
			return a.Counts.High > b.Counts.High
		}
		return a.ImageID < b.ImageID
	})
	return out
}

// distinctWorkloads counts workloads, not containers: a sidecar and its app
// in one pod are one place to deploy.
func distinctWorkloads(list []ImagePlacement) int {
	seen := map[string]bool{}
	for _, p := range list {
		seen[p.Namespace+"|"+p.Workload] = true
	}
	return len(seen)
}

// bestPair is the package, installed and fixed version most workloads run;
// on a tie a pair with a fix wins, then the first in order.
func bestPair(pairs map[[3]string]int) [3]string {
	keys := make([][3]string, 0, len(pairs))
	for k := range pairs {
		keys = append(keys, k)
	}
	sort.Slice(keys, func(i, j int) bool {
		a, b := keys[i], keys[j]
		if pairs[a] != pairs[b] {
			return pairs[a] > pairs[b]
		}
		if (a[2] != "") != (b[2] != "") {
			return a[2] != ""
		}
		return strings.Join(a[:], "|") < strings.Join(b[:], "|")
	})
	if len(keys) == 0 {
		return [3]string{}
	}
	return keys[0]
}
