package artemis

import (
	"context"
	"fmt"
	"regexp"
	"sort"
	"strings"
	"time"
)

// Observability phase 15.5: a service's version from the image its pods run.
//
// No span carries service.version (the agent's own spans have no SDK), so the
// Deployments page was empty everywhere. The agent does say which image
// digest each container of a workload runs (artemis_container_image_info), and
// a pod's service and workload are known from artemis_pod_tags and
// artemis_pod_owner. A digest that appears is a deployment.
//
// Agent 0.16.1 adds `image_tag`, the tag alone (phase 16.4); an `image` label
// holding a whole reference is read too. Without either the version is the
// short digest. A registry host or repository path never leaves this file:
// image names can hold internal hosts.

// SourceSpan and SourceImage say where a version came from.
const (
	SourceSpan  = "span"
	SourceImage = "image"
)

// sidecarContainer matches containers that are not the service itself.
var sidecarContainer = regexp.MustCompile(`(?i)istio|envoy|linkerd|artemis|otel|opentelemetry|fluent|filebeat|promtail|datadog|vault-agent|sidecar|cloud-sql-proxy|oauth2-proxy|exporter`)

// versionTag is a tag worth showing: what a registry allows, and short.
var versionTag = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9._+-]{0,63}$`)

// versionName is the tag of image when it has one other than latest, else the
// first eight hex digits of the digest. It never returns a host or path.
func versionName(image, imageID string) string {
	return versionNameOf(image, "", imageID)
}

// versionNameOf prefers the agent's image_tag, then a tag in image, then the
// short digest. "latest" names no version.
func versionNameOf(image, imageTag, imageID string) string {
	if imageTag != "" && imageTag != "latest" && versionTag.MatchString(imageTag) {
		return imageTag
	}
	if image != "" {
		name := image
		if at := strings.Index(name, "@"); at >= 0 {
			name = name[:at]
		}
		name = name[strings.LastIndex(name, "/")+1:]
		if colon := strings.LastIndex(name, ":"); colon >= 0 {
			if tag := name[colon+1:]; tag != "" && tag != "latest" && versionTag.MatchString(tag) {
				return tag
			}
		}
	}
	digest := imageID
	if at := strings.LastIndex(digest, "@"); at >= 0 {
		digest = digest[at+1:]
	}
	digest = strings.TrimPrefix(digest, "sha256:")
	if digest == "" {
		return ""
	}
	if len(digest) > 8 {
		digest = digest[:8]
	}
	return "sha256:" + digest
}

// ImageVersions are the versions the workspace's services ran in a range, by
// service name, oldest first, and the pods each service has now.
type ImageVersions struct {
	Versions map[string][]VersionRow
	Pods     map[string]int
	// PodsIn is the pods each service runs now per namespace.
	PodsIn map[string]map[string]int
}

// currentWithin is how recently an image must have been reported to count as
// running now.
const currentWithin = 10 * time.Minute

// ImageVersions reads them. The same range gives the same answer for 30 s.
func (s *Service) ImageVersions(ctx context.Context, w Workspace, r Range) (*ImageVersions, error) {
	key := "image-versions|" + w.Key() + "|" + r.Key
	if value, ok := s.cached(key); ok {
		return value.(*ImageVersions), nil
	}
	window := promDuration(r.Duration)
	cluster := quote(w.Cluster)
	const by = "cluster, namespace, workload, container, image, image_tag, image_id"
	b := s.newBatch(ctx, r)
	image := "artemis_container_image_info" + nodeSelector(w)
	tag, owner := nodeSelector(w, "project="+quote(w.Project), `service!=""`), nodeSelector(w)
	first, last := fmt.Sprintf("tfirst_over_time(%s[%s])", image, window), fmt.Sprintf("tlast_over_time(%s[%s])", image, window)
	tags, owners := fmt.Sprintf("last_over_time(artemis_pod_tags%s[%s])", tag, window), fmt.Sprintf("last_over_time(artemis_pod_owner%s[%s])", owner, window)
	if b.days() {
		first = overDays("min_over_time", dayImageFirst+nodeSelector(w), "tfirst_over_time", image, r.Duration)
		last = overDays("max_over_time", dayImageLast+nodeSelector(w), "tlast_over_time", image, r.Duration)
		tags = overDays("last_over_time", dayPodTags+tag, "last_over_time", "artemis_pod_tags"+tag, r.Duration)
		owners = overDays("last_over_time", dayPodOwner+owner, "last_over_time", "artemis_pod_owner"+owner, r.Duration)
	}
	b.instant("first", inNamespaces(w, fmt.Sprintf("min by (%s) (%s)", by, first)))
	b.instant("last", inNamespaces(w, fmt.Sprintf("max by (%s) (%s)", by, last)))
	b.instant("tags", fmt.Sprintf("group by (namespace, pod, service) (%s)", tags))
	b.instant("owners", inNamespaces(w, fmt.Sprintf("max by (cluster, namespace, pod, owner_kind, owner_name) (%s)", owners)))
	b.instant("now", fmt.Sprintf(`group by (namespace, pod, service) (artemis_pod_tags{cluster=%s,project=%s,service!=""})`, cluster, quote(w.Project)))
	if err := b.wait(); err != nil {
		return nil, err
	}
	out := buildImageVersions(b.samples, b.at, r)
	s.remember(key, out)
	return out, nil
}

// buildImageVersions joins the five answers; it is a pure function so the
// rules can be tested without a metrics store.
func buildImageVersions(samples map[string][]Sample, at time.Time, r Range) *ImageVersions {
	owners := map[string]string{} // namespace/pod → namespace/workload
	for _, sample := range samples["owners"] {
		_, name := workloadOf(sample.Labels["owner_kind"], sample.Labels["owner_name"])
		if name != "" {
			owners[podKey(sample.Labels)] = sample.Labels["namespace"] + "/" + name
		}
	}
	services := map[string]map[string]bool{} // namespace/workload → services
	for _, sample := range samples["tags"] {
		workload, ok := owners[podKey(sample.Labels)]
		if !ok {
			continue
		}
		if services[workload] == nil {
			services[workload] = map[string]bool{}
		}
		services[workload][sample.Labels["service"]] = true
	}

	type image struct {
		workload, container, version string
		first, last                  time.Time
	}
	imageKey := func(l map[string]string) string {
		return l["namespace"] + "/" + l["workload"] + "\x00" + l["container"] + "\x00" + l["image_id"] + "\x00" + l["image"] + "\x00" + l["image_tag"]
	}
	images := map[string]*image{}
	for _, sample := range samples["first"] {
		version := versionNameOf(sample.Labels["image"], sample.Labels["image_tag"], sample.Labels["image_id"])
		if version == "" || sample.Value <= 0 {
			continue
		}
		images[imageKey(sample.Labels)] = &image{workload: sample.Labels["namespace"] + "/" + sample.Labels["workload"],
			container: sample.Labels["container"], version: version, first: time.Unix(int64(sample.Value), 0).UTC()}
	}
	for _, sample := range samples["last"] {
		if img := images[imageKey(sample.Labels)]; img != nil && sample.Value > 0 {
			img.last = time.Unix(int64(sample.Value), 0).UTC()
		}
	}

	// The main container of a workload: not a sidecar, and the one named like
	// the workload when there are several.
	main := map[string]string{}
	containers := map[string][]string{}
	for _, img := range images {
		containers[img.workload] = append(containers[img.workload], img.container)
	}
	for workload, names := range containers {
		sort.Strings(names)
		var app []string
		for _, name := range names {
			if !sidecarContainer.MatchString(name) {
				app = append(app, name)
			}
		}
		if len(app) == 0 {
			app = names
		}
		main[workload] = app[0]
		short := workload[strings.Index(workload, "/")+1:]
		for _, name := range app {
			if name == short {
				main[workload] = name
				break
			}
		}
	}

	rangeStart := at.Add(-r.Duration)
	tolerance := r.Step
	if tolerance < 2*time.Minute {
		tolerance = 2 * time.Minute
	}
	byService := map[string]map[string]*VersionRow{}
	for _, img := range images {
		if main[img.workload] != img.container || img.last.IsZero() {
			continue
		}
		for service := range services[img.workload] {
			if byService[service] == nil {
				byService[service] = map[string]*VersionRow{}
			}
			row := byService[service][img.version]
			if row == nil {
				byService[service][img.version] = &VersionRow{Service: service, Version: img.version, FirstSeen: img.first, LastSeen: img.last, Source: SourceImage}
				continue
			}
			if img.first.Before(row.FirstSeen) {
				row.FirstSeen = img.first
			}
			if img.last.After(row.LastSeen) {
				row.LastSeen = img.last
			}
		}
	}

	// The version each workload runs now, when its main container runs one
	// image: its pods count for that version (sit and uat run the same service
	// at different versions, each with its own pods).
	running := map[string]map[string]bool{} // namespace/workload → versions now
	for _, img := range images {
		if main[img.workload] != img.container || img.last.Before(at.Add(-currentWithin)) {
			continue
		}
		if running[img.workload] == nil {
			running[img.workload] = map[string]bool{}
		}
		running[img.workload][img.version] = true
	}
	pods := map[string]int{}
	podsIn := map[string]map[string]int{} // service → namespace → pods
	podsOf := map[string]map[string]int{} // service → version → pods
	seenPod := map[string]bool{}
	for _, sample := range samples["now"] {
		k := podKey(sample.Labels) + "\x00" + sample.Labels["service"]
		if seenPod[k] {
			continue
		}
		seenPod[k] = true
		service := sample.Labels["service"]
		pods[service]++
		if podsIn[service] == nil {
			podsIn[service] = map[string]int{}
		}
		podsIn[service][sample.Labels["namespace"]]++
		if versions := running[owners[podKey(sample.Labels)]]; len(versions) == 1 {
			for version := range versions {
				if podsOf[service] == nil {
					podsOf[service] = map[string]int{}
				}
				podsOf[service][version]++
			}
		}
	}

	out := &ImageVersions{Versions: map[string][]VersionRow{}, Pods: pods, PodsIn: podsIn}
	for service, set := range byService {
		rows := make([]VersionRow, 0, len(set))
		for _, row := range set {
			// A version first reported at the range's start was already running.
			row.Deployed = row.FirstSeen.After(rangeStart.Add(tolerance))
			rows = append(rows, *row)
		}
		sort.Slice(rows, func(i, j int) bool {
			if !rows[i].FirstSeen.Equal(rows[j].FirstSeen) {
				return rows[i].FirstSeen.Before(rows[j].FirstSeen)
			}
			return rows[i].Version < rows[j].Version
		})
		if byVersion := podsOf[service]; len(byVersion) > 0 {
			for i := range rows {
				if n, ok := byVersion[rows[i].Version]; ok {
					count := n
					rows[i].Pods = &count
				}
			}
			out.Versions[service] = rows
			continue
		}
		// Otherwise pods are known per service only: say so when one version
		// runs now.
		var current []int
		for i := range rows {
			if !rows[i].LastSeen.Before(at.Add(-currentWithin)) {
				current = append(current, i)
			}
		}
		if n, ok := pods[service]; ok && len(current) == 1 {
			count := n
			rows[current[0]].Pods = &count
		}
		out.Versions[service] = rows
	}
	return out
}

// versionsOf is a service's rows; a merged CronJob group gets the rows of
// every run, one per version.
func (v *ImageVersions) versionsOf(name string, group bool) []VersionRow {
	if v == nil {
		return nil
	}
	if !group {
		return v.Versions[name]
	}
	re, err := regexp.Compile("^(?:" + jobRunPattern(name) + ")$")
	if err != nil {
		return nil
	}
	merged := map[string]*VersionRow{}
	for service, rows := range v.Versions {
		if !re.MatchString(service) {
			continue
		}
		for _, row := range rows {
			row.Service = name
			row.Pods = nil
			if have := merged[row.Version]; have != nil {
				if row.FirstSeen.Before(have.FirstSeen) {
					have.FirstSeen = row.FirstSeen
				}
				if row.LastSeen.After(have.LastSeen) {
					have.LastSeen = row.LastSeen
				}
				have.Deployed = have.Deployed && row.Deployed
				continue
			}
			copied := row
			merged[row.Version] = &copied
		}
	}
	out := make([]VersionRow, 0, len(merged))
	for _, row := range merged {
		out = append(out, *row)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].FirstSeen.Before(out[j].FirstSeen) })
	return out
}

// mergeImageVersions adds the image versions to the span versions. A service
// whose spans name a version keeps those; one that spans cannot name (the
// "(no version)" row) takes the image's.
func mergeImageVersions(span []VersionRow, image map[string][]VersionRow) []VersionRow {
	named := map[string]bool{}
	for _, row := range span {
		if row.Version != "(no version)" && row.Version != "" {
			named[row.Service] = true
		}
	}
	out := make([]VersionRow, 0, len(span))
	unversioned := map[string]VersionRow{}
	for _, row := range span {
		if row.Version == "(no version)" && len(image[row.Service]) > 0 {
			unversioned[row.Service] = row
			continue
		}
		out = append(out, row)
	}
	for service, rows := range image {
		if named[service] {
			continue
		}
		// One image over the whole range served every request the spans
		// counted; with several, the requests cannot be split between them.
		if traffic, ok := unversioned[service]; ok && len(rows) == 1 {
			row := rows[0]
			row.Requests, row.ErrorPct, row.P95Ms = traffic.Requests, traffic.ErrorPct, traffic.P95Ms
			out = append(out, row)
			continue
		}
		out = append(out, rows...)
	}
	return out
}

// nameImageTraffic names an unversioned traffic line after the image its
// service ran when it ran one image all range, else after the service alone,
// so the chart and the table name the same versions.
func nameImageTraffic(traffic []NamedSeries, image map[string][]VersionRow) []NamedSeries {
	for i, line := range traffic {
		service, found := strings.CutSuffix(line.Name, " (no version)")
		if !found {
			continue
		}
		switch rows := image[service]; len(rows) {
		case 0:
		case 1:
			traffic[i].Name = service + " " + rows[0].Version
		default:
			traffic[i].Name = service + " (all versions)"
		}
	}
	return traffic
}
