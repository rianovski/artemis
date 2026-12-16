package artemis

import (
	"context"
	"strings"
	"sync"
	"testing"
	"time"
)

func TestVersionNameReadsTheAgentsImageTag(t *testing.T) {
	digest := "sha256:79d1c8e33575cc97f4a0b8548e76841cdeb34185c0fb44271b230314a213a891"
	for _, c := range []struct{ tag, want string }{
		{"1.4.2", "1.4.2"},
		{"v2-rc.1", "v2-rc.1"},
		{"latest", "sha256:79d1c8e3"},
		{"", "sha256:79d1c8e3"},
		{"bad tag", "sha256:79d1c8e3"},
	} {
		if got := versionNameOf("", c.tag, digest); got != c.want {
			t.Errorf("versionNameOf(tag %q) = %q, want %q", c.tag, got, c.want)
		}
	}
	// The agent's tag wins over a reference's.
	if got := versionNameOf("hub/x:1.0", "2.0", digest); got != "2.0" {
		t.Errorf("tag order = %q", got)
	}
}

func TestVersionNameKeepsTagsAndNeverAHost(t *testing.T) {
	digest := "sha256:79d1c8e33575cc97f4a0b8548e76841cdeb34185c0fb44271b230314a213a891"
	for _, c := range []struct{ image, id, want string }{
		{"", digest, "sha256:79d1c8e3"},
		{"registry.internal.example.com:5000/team/orders:1.4.2", digest, "1.4.2"},
		{"registry.example.com/team/orders:1.4.2@sha256:abcd", digest, "1.4.2"},
		{"registry.example.com/team/orders:latest", digest, "sha256:79d1c8e3"},
		{"registry.example.com/team/orders", digest, "sha256:79d1c8e3"},
		{"orders:bad tag", digest, "sha256:79d1c8e3"},
		{"", "docker-pullable://x/y@" + digest, "sha256:79d1c8e3"},
		{"", "", ""},
	} {
		got := versionName(c.image, c.id)
		if got != c.want {
			t.Errorf("versionName(%q, %q) = %q, want %q", c.image, c.id, got, c.want)
		}
		if strings.Contains(got, "/") || strings.Contains(got, "example") {
			t.Errorf("version %q leaks an image path", got)
		}
	}
}

var imgNow = time.Date(2026, 11, 10, 9, 0, 0, 0, time.UTC)

func imageSample(workload, container, digest string, ts time.Time) Sample {
	return Sample{Labels: map[string]string{"namespace": "shop", "workload": workload, "container": container, "image_id": digest}, Value: float64(ts.Unix())}
}

func imageFixture() map[string][]Sample {
	podOrders := func(pod string) map[string]string {
		return map[string]string{"namespace": "shop", "pod": pod, "service": "orders"}
	}
	return map[string][]Sample{
		"first": {
			// The old version was already running at the range start, the new one arrived 3 hours ago.
			imageSample("orders", "orders", "sha256:aaaaaaaa11112222", imgNow.Add(-6*time.Hour)),
			imageSample("orders", "orders", "sha256:bbbbbbbb33334444", imgNow.Add(-3*time.Hour)),
			imageSample("orders", "istio-proxy", "sha256:cccccccc55556666", imgNow.Add(-1*time.Hour)),
			imageSample("batch", "worker", "sha256:dddddddd77778888", imgNow.Add(-2*time.Hour)),
		},
		"last": {
			imageSample("orders", "orders", "sha256:aaaaaaaa11112222", imgNow.Add(-3*time.Hour)),
			imageSample("orders", "orders", "sha256:bbbbbbbb33334444", imgNow),
			imageSample("orders", "istio-proxy", "sha256:cccccccc55556666", imgNow),
			imageSample("batch", "worker", "sha256:dddddddd77778888", imgNow),
		},
		"tags": {
			{Labels: podOrders("orders-7d9f-aaa"), Value: 1}, {Labels: podOrders("orders-7d9f-bbb"), Value: 1},
			{Labels: map[string]string{"namespace": "shop", "pod": "batch-1", "service": "batch"}, Value: 1},
		},
		"owners": {
			{Labels: map[string]string{"namespace": "shop", "pod": "orders-7d9f-aaa", "owner_kind": "ReplicaSet", "owner_name": "orders-7d9f6c5b8"}, Value: 1},
			{Labels: map[string]string{"namespace": "shop", "pod": "orders-7d9f-bbb", "owner_kind": "ReplicaSet", "owner_name": "orders-7d9f6c5b8"}, Value: 1},
			{Labels: map[string]string{"namespace": "shop", "pod": "batch-1", "owner_kind": "StatefulSet", "owner_name": "batch"}, Value: 1},
		},
		"now": {
			{Labels: podOrders("orders-7d9f-aaa"), Value: 1}, {Labels: podOrders("orders-7d9f-bbb"), Value: 1},
		},
	}
}

func TestImageVersionsComeFromTheMainContainerAndKnowWhenTheyArrived(t *testing.T) {
	r, _ := parseRangeAt("6h", imgNow)
	got := buildImageVersions(imageFixture(), imgNow, r)
	rows := got.Versions["orders"]
	if len(rows) != 2 {
		t.Fatalf("orders versions = %+v (the istio sidecar must not be one)", rows)
	}
	old, fresh := rows[0], rows[1]
	if old.Version != "sha256:aaaaaaaa" || old.Deployed || old.Source != SourceImage {
		t.Errorf("the version running at the range start is not a deployment: %+v", old)
	}
	if fresh.Version != "sha256:bbbbbbbb" || !fresh.Deployed || !fresh.FirstSeen.Equal(imgNow.Add(-3*time.Hour)) {
		t.Errorf("new version = %+v", fresh)
	}
	if old.Pods != nil || fresh.Pods == nil || *fresh.Pods != 2 {
		t.Errorf("pods are known only for the one version running now: old=%v new=%v", old.Pods, fresh.Pods)
	}
	if len(got.Versions["batch"]) != 1 {
		t.Errorf("a workload with one container still has its version: %+v", got.Versions)
	}
}

func TestMergeImageVersionsKeepsSpanVersionsAndFillsTheUnversioned(t *testing.T) {
	image := map[string][]VersionRow{
		"orders": {{Service: "orders", Version: "sha256:bbbbbbbb", Source: SourceImage}},
		"named":  {{Service: "named", Version: "sha256:cccccccc", Source: SourceImage}},
		"quiet":  {{Service: "quiet", Version: "sha256:dddddddd", Source: SourceImage}},
	}
	span := []VersionRow{
		{Service: "orders", Version: "(no version)", Source: SourceSpan},
		{Service: "named", Version: "2.0.0", Source: SourceSpan},
	}
	got := mergeImageVersions(span, image)
	have := map[string]string{}
	for _, row := range got {
		have[row.Service+"/"+row.Version] = row.Source
	}
	want := map[string]string{"orders/sha256:bbbbbbbb": SourceImage, "named/2.0.0": SourceSpan, "quiet/sha256:dddddddd": SourceImage}
	if len(have) != len(want) {
		t.Fatalf("merged = %v", have)
	}
	for k, source := range want {
		if have[k] != source {
			t.Errorf("%s: source %q, want %q (all %v)", k, have[k], source, have)
		}
	}
}

func ptr(v float64) *float64 { return &v }

func TestJudgeDeploymentNeedsTrafficAndARealRise(t *testing.T) {
	window := 30 * time.Minute
	for _, c := range []struct {
		name          string
		before, after windowStat
		faulty        bool
	}{
		{"errors up from 1 to 6", windowStat{ptr(2), ptr(1), ptr(80)}, windowStat{ptr(2), ptr(6), ptr(90)}, true},
		{"errors up only 1.5 points", windowStat{ptr(2), ptr(1), ptr(80)}, windowStat{ptr(2), ptr(2.5), ptr(90)}, false},
		{"errors up 2 points but not double", windowStat{ptr(2), ptr(10), ptr(80)}, windowStat{ptr(2), ptr(12), ptr(90)}, false},
		{"p95 three times and 200 ms more", windowStat{ptr(2), ptr(0), ptr(100)}, windowStat{ptr(2), ptr(0), ptr(300)}, true},
		{"p95 doubled but only 40 ms", windowStat{ptr(2), ptr(0), ptr(40)}, windowStat{ptr(2), ptr(0), ptr(80)}, false},
		{"p95 +110 ms but under 1.5 times", windowStat{ptr(2), ptr(0), ptr(900)}, windowStat{ptr(2), ptr(0), ptr(1010)}, false},
		{"too quiet after", windowStat{ptr(2), ptr(1), ptr(80)}, windowStat{ptr(0.01), ptr(50), ptr(9000)}, false},
		{"too quiet before", windowStat{ptr(0.01), ptr(0), ptr(80)}, windowStat{ptr(2), ptr(50), ptr(9000)}, false},
		{"no traffic figures", windowStat{}, windowStat{}, false},
	} {
		faulty, ev := judgeDeployment(c.before, c.after, window)
		if faulty != c.faulty {
			t.Errorf("%s: faulty = %v, want %v (%+v)", c.name, faulty, c.faulty, ev.Reasons)
		}
		if faulty && len(ev.Reasons) == 0 {
			t.Errorf("%s: a faulty deployment must say why", c.name)
		}
	}
}

// timedQuerier answers by the evaluation time as well as the expression.
type timedQuerier struct {
	mu    sync.Mutex
	asked int
	fn    func(expr string, at time.Time) []Sample
}

func (q *timedQuerier) Query(_ context.Context, expr string, at time.Time) ([]Sample, error) {
	q.mu.Lock()
	q.asked++
	q.mu.Unlock()
	return q.fn(expr, at), nil
}

func (q *timedQuerier) QueryRange(context.Context, string, time.Time, time.Time, time.Duration) ([]Series, error) {
	return nil, nil
}

// serviceWithRelease answers the image queries with a release 2 hours ago and
// the traffic queries with figures that depend on which side of it they are.
func serviceWithRelease(releaseAt time.Time, before, after windowStat) *Service {
	fix := imageFixture()
	fix["first"][1] = imageSample("orders", "orders", "sha256:bbbbbbbb33334444", releaseAt)
	fix["first"][3] = imageSample("batch", "worker", "sha256:dddddddd77778888", imgNow.Add(-6*time.Hour))
	q := &timedQuerier{fn: func(expr string, at time.Time) []Sample {
		switch {
		case strings.Contains(expr, "tfirst_over_time"):
			return fix["first"]
		case strings.Contains(expr, "tlast_over_time"):
			return fix["last"]
		case strings.Contains(expr, "artemis_pod_owner"):
			return fix["owners"]
		case strings.Contains(expr, "last_over_time(artemis_pod_tags"):
			return fix["tags"]
		case strings.Contains(expr, "artemis_pod_tags"):
			return fix["now"]
		}
		stat := after
		if !at.After(releaseAt) {
			stat = before
		}
		var value *float64
		switch {
		case strings.HasPrefix(expr, "histogram_quantile"):
			if stat.p95Ms != nil {
				value = ptr(*stat.p95Ms / 1000)
			}
		case strings.HasPrefix(expr, "100 *"):
			value = stat.errorPct
		default:
			value = stat.rps
		}
		if value == nil {
			return nil
		}
		return []Sample{{Labels: map[string]string{}, Value: *value}}
	}}
	return NewService(q).WithClock(func() time.Time { return imgNow })
}

func TestServiceDeploymentsFlagsAVersionThatMadeTheServiceWorse(t *testing.T) {
	release := imgNow.Add(-2 * time.Hour)
	s := serviceWithRelease(release, windowStat{ptr(3), ptr(0.5), ptr(120)}, windowStat{ptr(3), ptr(9), ptr(150)})
	r, _ := parseRangeAt("6h", imgNow)
	rows := s.serviceDeployments(context.Background(), demo, "orders", false, r, []string{serviceLabel("orders")}, latencyExclusions(), errorExclusions())
	if len(rows) != 2 {
		t.Fatalf("rows = %+v", rows)
	}
	fresh, old := rows[0], rows[1]
	if fresh.Version != "sha256:bbbbbbbb" || !fresh.Deployed || !fresh.Checked || !fresh.Faulty {
		t.Fatalf("the new version should be judged faulty: %+v", fresh)
	}
	if fresh.Evidence == nil || len(fresh.Evidence.Reasons) == 0 || !strings.Contains(fresh.evidenceText(), "error rate rose from 0.5% to 9.0%") {
		t.Errorf("evidence = %+v / %q", fresh.Evidence, fresh.evidenceText())
	}
	if fresh.Requests == nil || fresh.ErrorPct == nil || fresh.P95Ms == nil {
		t.Errorf("a version carries the figures of the time it ran: %+v", fresh)
	}
	if old.Deployed || old.Checked || old.Faulty {
		t.Errorf("a version already running at the start is never judged: %+v", old)
	}

	found := faultyDeploymentFindings(rows)
	if len(found) != 1 || found[0].Severity != "critical" || found[0].Kind != "faulty_deployment" || found[0].Target.Type != "version" {
		t.Fatalf("findings = %+v", found)
	}
	if hasFindingFor(found, "sha256:bbbbbbbb") == false || hasFindingFor(found, "x") {
		t.Error("hasFindingFor must match by version")
	}
}

func TestServiceDeploymentsLeavesAHealthyOrTooRecentDeploymentUnflagged(t *testing.T) {
	r, _ := parseRangeAt("6h", imgNow)
	same := windowStat{ptr(3), ptr(0.5), ptr(120)}
	s := serviceWithRelease(imgNow.Add(-2*time.Hour), same, same)
	rows := s.serviceDeployments(context.Background(), demo, "orders", false, r, []string{serviceLabel("orders")}, latencyExclusions(), errorExclusions())
	if !rows[0].Checked || rows[0].Faulty {
		t.Errorf("an unchanged service is checked and fine: %+v", rows[0])
	}
	recent := serviceWithRelease(imgNow.Add(-5*time.Minute), windowStat{ptr(3), ptr(0.5), ptr(120)}, windowStat{ptr(3), ptr(40), ptr(5000)})
	rows = recent.serviceDeployments(context.Background(), demo, "orders", false, r, []string{serviceLabel("orders")}, latencyExclusions(), errorExclusions())
	if rows[0].Checked || rows[0].Faulty {
		t.Errorf("five minutes is too little to judge: %+v", rows[0])
	}
}

func TestDeploymentChecksReachHomeAsACriticalServiceSignal(t *testing.T) {
	release := imgNow.Add(-2 * time.Hour)
	s := serviceWithRelease(release, windowStat{ptr(3), ptr(0.5), ptr(120)}, windowStat{ptr(3), ptr(0.5), ptr(900)})
	r, _ := parseRangeAt("6h", imgNow)
	checks, err := s.DeploymentChecks(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	if checks.Checked != 1 || len(checks.Faulty) != 1 || checks.Faulty[0].Service != "orders" {
		t.Fatalf("checks = %+v", checks)
	}
	in := healthInputs()
	in.Deploys = checks
	h := BuildHealth(in)
	issue := issueFor(t, h, "service", "orders")
	if issue.Severity != HealthCritical || issue.Signals[0].Source != "deployment" || issue.Signals[0].Reason != "faulty_deployment" {
		t.Errorf("issue = %+v", issue)
	}
	if src := sourceFor(t, h, "deployments"); src.Status != "ok" || src.Found != 1 || src.Checked != 1 {
		t.Errorf("source = %+v", src)
	}
	// Without the check the source is simply absent.
	for _, src := range BuildHealth(healthInputs()).Sources {
		if src.Key == "deployments" {
			t.Error("deployments must not be a source before it was read")
		}
	}
}

func TestBuildImageVersionsPodsPerVersion(t *testing.T) {
	at := time.Date(2026, 11, 17, 14, 0, 0, 0, time.UTC)
	r := Range{Key: "1h", Duration: time.Hour, Step: time.Minute}
	img := func(ns, tag string, v float64) Sample {
		return Sample{Labels: map[string]string{"namespace": ns, "workload": "content", "container": "content", "image": "reg/content", "image_tag": tag, "image_id": tag}, Value: v}
	}
	pod := func(ns, name string) map[string]string {
		return map[string]string{"namespace": ns, "pod": name, "service": "content-svc", "owner_kind": "Deployment", "owner_name": "content"}
	}
	start := float64(at.Add(-time.Hour).Unix())
	now := float64(at.Unix())
	samples := map[string][]Sample{
		"first":  {img("sit", "2.0.2", start), img("uat", "2.2.0", start)},
		"last":   {img("sit", "2.0.2", now), img("uat", "2.2.0", now)},
		"tags":   {{Labels: pod("sit", "a")}, {Labels: pod("uat", "b")}, {Labels: pod("uat", "c")}},
		"owners": {{Labels: pod("sit", "a")}, {Labels: pod("uat", "b")}, {Labels: pod("uat", "c")}},
		"now":    {{Labels: pod("sit", "a")}, {Labels: pod("uat", "b")}, {Labels: pod("uat", "c")}},
	}
	out := buildImageVersions(samples, at, r)
	got := map[string]int{}
	for _, row := range out.Versions["content-svc"] {
		if row.Pods == nil {
			t.Fatalf("version %s has no pod count", row.Version)
		}
		got[row.Version] = *row.Pods
	}
	if got["2.0.2"] != 1 || got["2.2.0"] != 2 {
		t.Errorf("pods per version = %v, want 2.0.2:1 2.2.0:2", got)
	}
}
