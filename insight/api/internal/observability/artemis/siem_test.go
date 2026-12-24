package artemis

import (
	"errors"
	"reflect"
	"testing"
	"time"
)

func TestParseThreatLineReadsTheAgentsLine(t *testing.T) {
	at := time.Unix(1794273611, 0).UTC()
	labels := map[string]string{"cluster": "demo-prod", "node": "aks-nodepool-1", "source": "artemis-threat"}
	hit, ok := parseThreatLine(labels, LogEntry{Time: at, Line: "event=threat rule=TD-003 severity=high binary=/tmp/yarn--1794273610895-0.80/node parent=/bin/sh namespace=prod workload=orders-api pod=orders-api-6594f67c7d-wtnqg"})
	if !ok {
		t.Fatal("the agent's line was refused")
	}
	want := siemHit{At: at, Cluster: "demo-prod", Node: "aks-nodepool-1", Namespace: "prod", Workload: "orders-api", Pod: "orders-api-6594f67c7d-wtnqg",
		Rule: "TD-003", Severity: "high", Binary: "/tmp/yarn--1794273610895-0.80/node", Parent: "/bin/sh"}
	if !reflect.DeepEqual(hit, want) {
		t.Fatalf("got %+v", hit)
	}
	spaced, ok := parseThreatLine(labels, LogEntry{Time: at, Line: "event=threat rule=TD-001 severity=high binary=/opt/my app/sh parent=- namespace=a workload=b pod=c"})
	if !ok || spaced.Binary != "/opt/my app/sh" || spaced.Parent != "" {
		t.Fatalf("a path with a space or an empty parent: %+v %v", spaced, ok)
	}
	// A host's own detection: no namespace, the host as the workload.
	onHost := map[string]string{"cluster": "vms", "node": "vm-1", "project": "erp", "source": "artemis-threat"}
	host, ok := parseThreatLine(onHost, LogEntry{Time: at, Line: "event=threat rule=TD-010 severity=high binary=/usr/bin/whoami parent=/bin/sh namespace= workload=vm-1 pod="})
	if !ok || host.Namespace != "" || host.Workload != "vm-1" || host.Project != "erp" || host.Pod != "" {
		t.Fatalf("a host's detection: %+v %v", host, ok)
	}
	for _, line := range []string{
		"level=info msg=hello",
		"event=threat rule=TD-010 severity=high binary=/bin/sh parent=- namespace= workload=b pod=",
		"event=threat rule=TD-001 severity=urgent binary=/bin/sh parent=- namespace=a workload=b pod=c",
		"event=threat rule=td1 severity=high binary=/bin/sh parent=- namespace=a workload=b pod=c",
		"event=threat rule=TD-001 severity=high binary=/bin/sh parent=- namespace=a\"}b workload=b pod=c",
		"event=threat rule=TD-001 severity=high binary=/bin/sh",
	} {
		if _, ok := parseThreatLine(labels, LogEntry{Time: at, Line: line}); ok {
			t.Errorf("accepted %q", line)
		}
	}
}

func TestGroupHitsMakesOneBatchPerRuleAndWorkload(t *testing.T) {
	base := time.Unix(1_700_000_000, 0).UTC()
	hit := func(min int, rule, sev, pod, binary string) siemHit {
		return siemHit{At: base.Add(time.Duration(min) * time.Minute), Cluster: "c", Namespace: "n", Workload: "w", Pod: pod, Node: "node-1", Rule: rule, Severity: sev, Binary: binary, Parent: "/bin/sh"}
	}
	hits := []siemHit{hit(5, "TD-003", "high", "p1", "/tmp/a"), hit(1, "TD-003", "high", "p2", "/tmp/b"), hit(3, "TD-003", "critical", "p1", "/tmp/a"), hit(2, "TD-004", "medium", "p1", "/usr/bin/curl")}
	for i := 0; i < 30; i++ {
		hits = append(hits, hit(10+i, "TD-004", "medium", "p1", "/usr/bin/curl"))
	}
	batches := groupHits(hits)
	if len(batches) != 2 {
		t.Fatalf("batches: %d", len(batches))
	}
	b := batches[0]
	if b.Key.Rule != "TD-003" || b.Count != 3 || b.Severity != "critical" || !b.First.Equal(base.Add(time.Minute)) || !b.Last.Equal(base.Add(5*time.Minute)) {
		t.Fatalf("TD-003 batch: %+v", b)
	}
	if b.Entities.Pods[0] != (NameCount{Name: "p1", Count: 2}) || b.Entities.Binaries[0].Name != "/tmp/a" || len(b.Entities.Nodes) != 1 {
		t.Fatalf("entities: %+v", b.Entities)
	}
	if !b.Samples[0].Time.Equal(base.Add(5 * time.Minute)) {
		t.Fatal("samples are not newest first")
	}
	if len(batches[1].Samples) != siemMaxSamples || batches[1].Count != 31 {
		t.Fatalf("samples are not capped: %d of %d", len(batches[1].Samples), batches[1].Count)
	}
}

func TestMergeEntitiesAddsCounts(t *testing.T) {
	merged := mergeEntities(SiemEntities{Pods: []NameCount{{Name: "a", Count: 2}}}, SiemEntities{Pods: []NameCount{{Name: "a", Count: 1}, {Name: "b", Count: 5}}})
	if len(merged.Pods) != 2 || merged.Pods[0] != (NameCount{Name: "b", Count: 5}) || merged.Pods[1].Count != 3 {
		t.Fatalf("%+v", merged.Pods)
	}
}

func TestSiemActionJoinsSuppressesOrOpens(t *testing.T) {
	now := time.Unix(1_700_000_000, 0)
	later, earlier := now.Add(time.Hour), now.Add(-time.Hour)
	cases := []struct {
		found  bool
		status string
		until  *time.Time
		want   string
	}{
		{false, "", nil, "create"},
		{true, "open", nil, "update"},
		{true, "review", nil, "update"},
		{true, "closed", nil, "create"},
		{true, "closed", &later, "suppress"},
		{true, "closed", &earlier, "create"},
	}
	for _, c := range cases {
		if got := siemAction(c.found, c.status, c.until, now); got != c.want {
			t.Errorf("%+v: %s", c, got)
		}
	}
}

func TestSiemChangeValidation(t *testing.T) {
	ok := []SiemChange{
		{ID: 1, Action: "status", Status: "review"},
		{ID: 1, Action: "status", Status: "closed", Resolution: "true_positive"},
		{ID: 1, Action: "status", Status: "closed", Resolution: "benign", SuppressDays: 30, SuppressReason: "yarn unpacks node under /tmp"},
		{ID: 1, Action: "assign", Assignee: "someone"},
		{ID: 1, Action: "assign"},
		{ID: 1, Action: "note", Note: "checked with the team"},
	}
	for _, c := range ok {
		if err := c.Validate(); err != nil {
			t.Errorf("%+v: %v", c, err)
		}
	}
	bad := []SiemChange{
		{ID: 0, Action: "note", Note: "x"},
		{ID: 1, Action: "status", Status: "done"},
		{ID: 1, Action: "status", Status: "closed"},
		{ID: 1, Action: "status", Status: "closed", Resolution: "true_positive", SuppressDays: 7, SuppressReason: "x"},
		{ID: 1, Action: "status", Status: "closed", Resolution: "benign", SuppressDays: 7},
		{ID: 1, Action: "status", Status: "closed", Resolution: "benign", SuppressDays: 400, SuppressReason: "x"},
		{ID: 1, Action: "note", Note: "   "},
		{ID: 1, Action: "delete"},
	}
	for _, c := range bad {
		if err := c.Validate(); !errors.Is(err, ErrInvalidSiemChange) {
			t.Errorf("%+v accepted", c)
		}
	}
	reopened := SiemChange{ID: 1, Action: "status", Status: "open", Resolution: "benign", SuppressDays: 3}
	if err := reopened.Validate(); err != nil || reopened.Resolution != "" || reopened.SuppressDays != 0 {
		t.Fatalf("reopening keeps a resolution: %+v %v", reopened, err)
	}
}

func TestEveryAgentRuleIsExplained(t *testing.T) {
	for i := 1; i <= 9; i++ {
		id := "TD-00" + string(rune('0'+i))
		r := siemRuleOf(id, "low")
		if r.Title == id || r.Tactic == "" || r.What == "" || r.Why == "" || len(r.Check) == 0 || len(r.Contain) == 0 {
			t.Errorf("%s is not explained", id)
		}
	}
	if r := siemRuleOf("TD-099", "high"); r.Title != "TD-099" || r.Severity != "high" {
		t.Errorf("an unknown rule: %+v", r)
	}
}

func TestANewScriptIsAFileNotAProgram(t *testing.T) {
	hit, ok := parseThreatLine(map[string]string{"cluster": "c1", "node": "vm-1", "project": "shop"}, LogEntry{
		Line: "event=threat rule=TD-013 severity=high binary=/var/www/html/uploads/x.php parent=/usr/sbin/php-fpm8.2 namespace= workload=vm-1 pod="})
	if !ok || hit.Binary != "" || hit.Parent != "" || len(hit.Paths) != 1 || hit.Paths[0] != "/var/www/html/uploads/x.php" {
		t.Fatalf("hit %+v %v", hit, ok)
	}
	if hit.Line != "file=/var/www/html/uploads/x.php server=/usr/sbin/php-fpm8.2" || siemRuleOf(hit.Rule, "").Why == "" {
		t.Fatalf("line %q", hit.Line)
	}
}
