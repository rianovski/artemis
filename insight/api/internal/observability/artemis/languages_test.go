package artemis

import (
	"context"
	"encoding/json"
	"strings"
	"testing"
	"time"
)

func TestServiceLanguagesComeFromTracesAndAccumulate(t *testing.T) {
	f := &fakeLogsTraces{traces: []TraceSummary{{spanAttrs: []map[string]string{
		{"service.name": "orders", "telemetry.sdk.language": "java"},
		{"service.name": "web", "telemetry.sdk.language": "nodejs"},
		{"service.name": "", "telemetry.sdk.language": "go"},
	}}}}
	s := NewService(f)
	now := time.Date(2026, 11, 14, 4, 0, 0, 0, time.UTC)
	s.now = func() time.Time { return now }
	if got := s.serviceLanguages(context.Background(), demo); len(got) != 0 {
		t.Fatalf("nothing is known before the first search: %v", got)
	}
	waitLanguages(s, demo)
	got := s.serviceLanguages(context.Background(), demo)
	if got["orders"] != "java" || got["web"] != "nodejs" || len(got) != 2 {
		t.Fatalf("languages = %v", got)
	}
	if len(f.traceQL) != 1 || !strings.HasPrefix(f.traceQL[0], "{ "+traceQLWorkspace(demo)+" && ") {
		t.Fatalf("the search must stay in the workspace: %v", f.traceQL)
	}
	s.serviceLanguages(context.Background(), demo)
	if len(f.traceQL) != 1 {
		t.Fatal("a fresh answer is not searched again")
	}
	f.traces = []TraceSummary{{spanAttrs: []map[string]string{{"service.name": "quiet", "telemetry.sdk.language": "python"}}}}
	now = now.Add(languagesFresh + time.Second)
	if got = s.serviceLanguages(context.Background(), demo); got["quiet"] != "" || got["orders"] != "java" {
		t.Fatalf("a stale answer is served while the search runs: %v", got)
	}
	waitLanguages(s, demo)
	got = s.serviceLanguages(context.Background(), demo)
	if got["orders"] != "java" || got["quiet"] != "python" {
		t.Fatalf("a later search adds to what was known: %v", got)
	}
}

func TestServiceDirectoryNamesLanguagesWithoutTouchingTheSharedOverview(t *testing.T) {
	f := &fakeLogsTraces{traces: []TraceSummary{{spanAttrs: []map[string]string{{"service.name": "orders", "telemetry.sdk.language": "go"}}}}}
	f.instant = []rule{{contains: "group by (service_name, k8s_namespace_name", samples: []Sample{svcSample("orders", 1), svcSample("web", 1)}}}
	s := NewService(f)
	r, _ := ParseRange("1h")
	if _, err := s.ServiceDirectory(context.Background(), demo, r); err != nil {
		t.Fatal(err)
	}
	waitLanguages(s, demo)
	got, err := s.ServiceDirectory(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	langs := map[string]string{}
	for _, row := range got.Services {
		langs[row.Name] = row.Language
	}
	if langs["orders"] != "go" || langs["web"] != "" {
		t.Fatalf("languages = %v", langs)
	}
	shared, _ := s.Overview(context.Background(), demo, r)
	for _, row := range shared.Services {
		if row.Language != "" {
			t.Fatalf("the cached overview must stay as it was: %+v", row)
		}
	}
}

func TestRuntimeLanguagesFillServicesWithoutSDKSpans(t *testing.T) {
	rows := []ServiceRow{{Name: "orders", Namespace: "shop"}, {Name: "orders-api", Namespace: "shop"}, {Name: "web", Namespace: "shop", Language: "go"}, {Name: "gw", Namespace: "shop"}}
	procs := []ProcessRow{
		{Name: "java", Command: "/opt/java/openjdk/bin/java -jar app.jar", Namespace: "shop", Pod: "orders-api-7d9f8-abcde"},
		{Name: "nginx", Command: "nginx: master process", Namespace: "shop", Pod: "gw-55c-x1"},
		{Name: "node", Command: "node server.js", Namespace: "shop", Pod: "orders-6b7-zz"},
		{Name: "python3", Command: "python3 -m app", Namespace: "other", Pod: "gw-1-2"},
		{Name: "node", Command: "node web.js", Namespace: "shop", Pod: "web-1-2"},
	}
	fillRuntimeLanguages(rows, procs)
	got := map[string]string{}
	for _, r := range rows {
		got[r.Name] = r.Language
	}
	want := map[string]string{"orders": "nodejs", "orders-api": "java", "web": "go", "gw": "nginx"}
	for k, v := range want {
		if got[k] != v {
			t.Fatalf("%s = %q, want %q (all %v)", k, got[k], v, got)
		}
	}
	if processLanguage("gunicorn", "") != "python" || processLanguage("app", "/usr/local/bin/app serve") != "" {
		t.Fatal("processLanguage")
	}
	// Well-known Go servers, seen on the chat app namespace (2026-11-20).
	for comm, command := range map[string]string{
		"prometheus":      "/bin/prometheus --config.file=/etc/prometheus.yaml",
		"harbor_jobservi": "/harbor/harbor_jobservice -c /etc/jobservice/config.yml",
		"harbor_core":     "/harbor/harbor_core",
		"hydra":           "hydra serve all",
		"grafana":         "grafana server --homepath=/usr/share/grafana",
	} {
		if got := processLanguage(comm, command); got != "go" {
			t.Fatalf("processLanguage(%q) = %q, want go", command, got)
		}
	}
	if got := processLanguage("service", "/service"); got != "" {
		t.Fatalf("an unknown binary must stay unmarked, got %q", got)
	}
	// Seen on the services the list left blank (all dev workspaces, 2026-11-20).
	for command, want := range map[string]string{
		"next-server (v15.3.2)":                        "nodejs",
		"npm run start-server":                         "nodejs",
		"searxng worker-1":                             "python",
		"nginx: worker process":                        "nginx",
		"redis-server *:6379":                          "redis",
		"valkey-server *:6379":                         "redis",
		"postgres: checkpointer":                       "postgresql",
		"mongod -f /data/automation-mongod.conf":       "mongodb",
		"haproxy -W -db -f /usr/local/etc/haproxy.cfg": "haproxy",
		"/usr/lib/erlang/erts-14/bin/inet_gethost 4":   "erlang",
	} {
		if got := processLanguage("", command); got != want {
			t.Fatalf("processLanguage(%q) = %q, want %q", command, got, want)
		}
	}
	// Only the busiest process speaks for its pod: mongod (C++) with the Go
	// mongodb-agent sidecar is not a Go service (auth-prod, 2026-11-20).
	db := []ServiceRow{{Name: "mongodb", Namespace: "data"}}
	fillRuntimeLanguages(db, []ProcessRow{
		{Name: "mongod", Command: "mongod -f /data/automation-mongod.conf", Namespace: "data", Pod: "mongodb-0"},
		{Name: "mongodb-agent", Command: "agent/mongodb-agent -healthCheckFilePath=/var/log/x", Namespace: "data", Pod: "mongodb-0"},
	})
	if db[0].Language != "mongodb" {
		t.Fatalf("mongod marks its pod MongoDB, not the sidecar's Go: got %q", db[0].Language)
	}
	// A read that missed mongod leaves the sidecar as the busiest process.
	db = []ServiceRow{{Name: "mongodb", Namespace: "data"}}
	fillRuntimeLanguages(db, []ProcessRow{{Name: "mongodb-agent", Command: "agent/mongodb-agent", Namespace: "data", Pod: "mongodb-0"}})
	if db[0].Language != "" {
		t.Fatalf("a sidecar alone must not mark the pod, got %q", db[0].Language)
	}
}

// A workspace with no services (a mobile project has no APM) must get "services": [] — null
// crashed the APM page on data.services.length (production, 2026-11-16).
func TestServiceDirectoryOfAWorkspaceWithoutServicesSendsAnEmptyList(t *testing.T) {
	r, _ := ParseRange("1h")
	got, err := NewService(&fakeQuerier{}).ServiceDirectory(context.Background(), Workspace{Cluster: "mobile", Project: "console-mobile"}, r)
	if err != nil {
		t.Fatal(err)
	}
	body, _ := json.Marshal(got)
	if !strings.Contains(string(body), `"services":[]`) {
		t.Fatalf("services not an empty list: %s", body)
	}
}

// The agent leaves an idle process out of some reads (alertmanager on
// auth-prod, 2026-11-20); its mark must not come and go between loads.
func TestRuntimeLanguagesAreRememberedBetweenReads(t *testing.T) {
	s := NewService(&fakeQuerier{})
	now := time.Date(2026, 11, 20, 1, 0, 0, 0, time.UTC)
	s.now = func() time.Time { return now }
	spans := map[string]string{"api": "go"}

	first := []ServiceRow{{Name: "alertmanager", Language: "go"}, {Name: "api", Language: "go"}}
	s.rememberRuntimeLanguages(demo, first, spans)

	now = now.Add(time.Hour)
	second := []ServiceRow{{Name: "alertmanager"}, {Name: "api"}, {Name: "nginx"}}
	s.rememberRuntimeLanguages(demo, second, spans)
	if second[0].Language != "go" || second[1].Language != "" || second[2].Language != "" {
		t.Fatalf("only a process's answer is remembered: %+v", second)
	}

	now = now.Add(runtimeLanguagesKeep)
	third := []ServiceRow{{Name: "alertmanager"}}
	s.rememberRuntimeLanguages(demo, third, spans)
	if third[0].Language != "" {
		t.Fatalf("a language not seen for %s is forgotten: %+v", runtimeLanguagesKeep, third)
	}
}

// hydra's namespace holds the hydra Deployment and a "postgresql" row whose
// StatefulSet pod is hydra-postgresql-0 (auth-prod, 2026-11-20): the
// postgres pod marked hydra and left postgresql blank.
func TestRuntimeLanguagesMatchAPodToTheRowItIsNamedFor(t *testing.T) {
	rows := []ServiceRow{{Name: "hydra", Namespace: "hydra"}, {Name: "postgresql", Namespace: "hydra"}, {Name: "web", Namespace: "shop"}}
	fillRuntimeLanguages(rows, []ProcessRow{
		{Name: "postgres", Command: "postgres: checkpointer", Namespace: "hydra", Pod: "hydra-postgresql-0"},
		{Name: "hydra", Command: "hydra serve all", Namespace: "hydra", Pod: "hydra-7c47c4855c-5zv86"},
		{Name: "node", Command: "node app.js", Namespace: "shop", Pod: "web-canary-1"},
	})
	got := map[string]string{}
	for _, r := range rows {
		got[r.Name] = r.Language
	}
	if got["hydra"] != "go" || got["postgresql"] != "postgresql" || got["web"] != "nodejs" {
		t.Fatalf("languages = %v", got)
	}
}

// waitLanguages waits for the background language search of w, if one runs.
func waitLanguages(s *Service, w Workspace) {
	s.mu.Lock()
	call := s.inflight["languages-search|"+w.Key()]
	s.mu.Unlock()
	if call != nil {
		<-call.done
	}
}

func TestServiceLanguagesNeverWaitOnASlowSearch(t *testing.T) {
	block := make(chan struct{})
	f := &fakeLogsTraces{}
	f.searchHook = func() { <-block }
	s := NewService(f)
	started := time.Now()
	if got := s.serviceLanguages(context.Background(), demo); got != nil {
		t.Fatalf("languages = %v", got)
	}
	if time.Since(started) > time.Second {
		t.Fatal("the read waited on the trace store")
	}
	close(block)
	waitLanguages(s, demo)
}
