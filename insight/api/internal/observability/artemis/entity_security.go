package artemis

import (
	"context"
	"errors"
	"fmt"
	"regexp"
	"sort"
)

// Observability phase 13.0: a vulnerability or an image opens its own panel,
// so the page can say where in the workspace it runs. Both read the same
// series as Security (artemis_container_image_info, artemis_image_vulnerability)
// and are scoped to the workspace's namespaces like every other query. The
// matcher's series are read through fromMatcher: written once per match, a
// bare read between two matches finds none.

// ErrUnknownFinding is a vulnerability or image the workspace does not run.
var ErrUnknownFinding = errors.New("artemis: not found in this workspace")

var (
	vulnID  = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9._:-]{2,63}$`)
	imageID = regexp.MustCompile(`^sha256:[0-9a-f]{64}$`)
)

// Placement is one container in the workspace running an image.
type Placement struct {
	Namespace    string `json:"namespace"`
	Workload     string `json:"workload"`
	WorkloadKind string `json:"workload_kind"`
	Container    string `json:"container"`
	ImageID      string `json:"image_id"`
}

// VulnerablePackage is one package an image carries a vulnerability in.
type VulnerablePackage struct {
	ImageID  string `json:"image_id"`
	Package  string `json:"package"`
	Version  string `json:"version"`
	Fixed    string `json:"fixed"`
	Severity string `json:"severity"`
}

// VulnerabilityUsage is where one vulnerability runs in the workspace.
type VulnerabilityUsage struct {
	ID       string              `json:"id"`
	Severity string              `json:"severity"`
	Packages []VulnerablePackage `json:"packages"`
	Affected []Placement         `json:"affected"`
}

// ImageVuln is one vulnerability in an image.
type ImageVuln struct {
	ID       string `json:"id"`
	Package  string `json:"package"`
	Version  string `json:"version"`
	Fixed    string `json:"fixed"`
	Severity string `json:"severity"`
}

// ImageUsage is one image: where it runs and what it carries.
type ImageUsage struct {
	ImageID         string         `json:"image_id"`
	Placements      []Placement    `json:"placements"`
	Vulnerabilities []ImageVuln    `json:"vulnerabilities"`
	Counts          SeverityCounts `json:"counts"`
}

var severityRank = map[string]int{"critical": 0, "high": 1, "medium": 2, "low": 3}

func rankOf(severity string) int {
	if r, ok := severityRank[severity]; ok {
		return r
	}
	return 4
}

func (s *Service) placements(b *batch, w Workspace, extra ...string) {
	b.instant("placements", inNamespaces(w, fmt.Sprintf("max by (cluster, namespace, workload, workload_kind, container, image_id) (artemis_container_image_info%s)", nodeSelector(w, extra...))))
}

func placementsOf(samples []Sample, keep func(imageID string) bool) []Placement {
	seen := map[string]bool{}
	out := []Placement{}
	for _, sample := range samples {
		l := sample.Labels
		if keep != nil && !keep(l["image_id"]) {
			continue
		}
		p := Placement{Namespace: l["namespace"], Workload: l["workload"], WorkloadKind: l["workload_kind"], Container: l["container"], ImageID: l["image_id"]}
		k := p.Namespace + "|" + p.Workload + "|" + p.Container + "|" + p.ImageID
		if seen[k] {
			continue
		}
		seen[k] = true
		out = append(out, p)
	}
	sort.Slice(out, func(i, j int) bool {
		a, b := out[i], out[j]
		return a.Namespace+"/"+a.Workload+"/"+a.Container < b.Namespace+"/"+b.Workload+"/"+b.Container
	})
	return out
}

// VulnerabilityOf says which images, packages and workloads in the workspace
// carry one vulnerability.
func (s *Service) VulnerabilityOf(ctx context.Context, w Workspace, r Range, id string) (*VulnerabilityUsage, error) {
	if !vulnID.MatchString(id) {
		return nil, ErrUnknownFinding
	}
	key := "vulnerability|" + w.Key() + "|" + id
	if value, ok := s.cached(key); ok {
		return value.(*VulnerabilityUsage), nil
	}
	b := s.newBatch(ctx, r)
	s.placements(b, w)
	b.instant("vulns", fmt.Sprintf("max by (image_id, package, version, fixed, severity) (%s)", fromMatcher(fmt.Sprintf("artemis_image_vulnerability{vuln=%s}", quote(id)))))
	if err := b.wait(); err != nil {
		return nil, err
	}
	images := map[string]bool{}
	for _, sample := range b.samples["placements"] {
		images[sample.Labels["image_id"]] = true
	}
	out := &VulnerabilityUsage{ID: id, Packages: []VulnerablePackage{}}
	carriers := map[string]bool{}
	for _, sample := range b.samples["vulns"] {
		l := sample.Labels
		if !images[l["image_id"]] {
			continue
		}
		carriers[l["image_id"]] = true
		out.Packages = append(out.Packages, VulnerablePackage{ImageID: l["image_id"], Package: l["package"], Version: l["version"], Fixed: l["fixed"], Severity: l["severity"]})
		if out.Severity == "" || rankOf(l["severity"]) < rankOf(out.Severity) {
			out.Severity = l["severity"]
		}
	}
	out.Affected = placementsOf(b.samples["placements"], func(image string) bool { return carriers[image] })
	if len(out.Affected) == 0 {
		return nil, ErrUnknownFinding
	}
	sort.Slice(out.Packages, func(i, j int) bool {
		a, b := out.Packages[i], out.Packages[j]
		return a.Package+a.Version+a.ImageID < b.Package+b.Version+b.ImageID
	})
	s.remember(key, out)
	return out, nil
}

// ImageOf says where one image runs in the workspace and what it carries.
func (s *Service) ImageOf(ctx context.Context, w Workspace, r Range, image string) (*ImageUsage, error) {
	if !imageID.MatchString(image) {
		return nil, ErrUnknownFinding
	}
	key := "image|" + w.Key() + "|" + image
	if value, ok := s.cached(key); ok {
		return value.(*ImageUsage), nil
	}
	b := s.newBatch(ctx, r)
	s.placements(b, w, "image_id="+quote(image))
	b.instant("vulns", fmt.Sprintf("max by (vuln, package, version, fixed, severity) (%s)", fromMatcher(fmt.Sprintf("artemis_image_vulnerability{image_id=%s}", quote(image)))))
	b.instant("counts", fmt.Sprintf("max by (severity) (%s)", fromMatcher(fmt.Sprintf("artemis_image_vulnerabilities{image_id=%s}", quote(image)))))
	if err := b.wait(); err != nil {
		return nil, err
	}
	out := &ImageUsage{ImageID: image, Placements: placementsOf(b.samples["placements"], nil), Vulnerabilities: []ImageVuln{}}
	if len(out.Placements) == 0 {
		return nil, ErrUnknownFinding
	}
	seen := map[string]bool{}
	for _, sample := range b.samples["vulns"] {
		l := sample.Labels
		k := l["vuln"] + "|" + l["package"]
		if seen[k] {
			continue
		}
		seen[k] = true
		out.Vulnerabilities = append(out.Vulnerabilities, ImageVuln{ID: l["vuln"], Package: l["package"], Version: l["version"], Fixed: l["fixed"], Severity: l["severity"]})
	}
	for _, sample := range b.samples["counts"] {
		out.Counts.add(sample.Labels["severity"], sample.Value)
	}
	sort.Slice(out.Vulnerabilities, func(i, j int) bool {
		a, b := out.Vulnerabilities[i], out.Vulnerabilities[j]
		if rankOf(a.Severity) != rankOf(b.Severity) {
			return rankOf(a.Severity) < rankOf(b.Severity)
		}
		if (a.Fixed != "") != (b.Fixed != "") {
			return a.Fixed != ""
		}
		return a.ID+a.Package < b.ID+b.Package
	})
	s.remember(key, out)
	return out, nil
}
