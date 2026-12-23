package artemis

import (
	"context"
	"errors"
	"reflect"
	"strconv"
	"strings"
	"testing"
	"time"
)

// A refused week-before comparison leaves the page standing, and says so;
// any other refused read still fails it.
func TestSecurityStandsWhenTheWeekBeforeIsTooLarge(t *testing.T) {
	r, _ := ParseRange("1h")
	f := &fakeQuerier{instant: []rule{{contains: "unless on (cluster, namespace, node, workload, binary)", err: errors.New("status 422 execution: query exceeds storage limits")}}}
	got, err := NewService(f).Security(context.Background(), demo, r)
	if err != nil {
		t.Fatalf("the optional read failed the page: %v", err)
	}
	if !got.RuntimeNewMissing {
		t.Fatal("the page does not say the New marks are missing")
	}
	f = &fakeQuerier{instant: []rule{{contains: "artemis_posture_control_failed", err: errors.New("boom")}}}
	if _, err := NewService(f).Security(context.Background(), demo, r); err == nil {
		t.Fatal("a needed read failed and the page still answered")
	}
}

func TestOwnsPod(t *testing.T) {
	for _, c := range []struct {
		workload, pod string
		want          bool
	}{
		{"orders", "orders-66676bcc6b-x7k2p", true},             // Deployment
		{"orders", "orders-6667b-x7k2p", true},                  // a short ReplicaSet hash
		{"node-agent", "node-agent-x7k2p", true},                // DaemonSet
		{"solr-zookeeper", "solr-zookeeper-2", true},            // StatefulSet
		{"backup", "backup-29384756-k8s2d", true},               // a CronJob's run
		{"backup-29384756", "backup-29384756-k8s2d", true},      // the same, from an agent that names the run
		{"toolbox", "toolbox", true},                            // a pod of its own
		{"api", "api-gateway-5d8f9c7b6d-x7k2p", false},          // another Deployment
		{"api", "api-proxy-x7k2p", false},                       // another DaemonSet
		{"api", "api-redis", false},                             // another pod of its own: no hash has an e or an i
		{"api", "apiserver-0", false},                           // only starts alike
		{"", "orders-66676bcc6b-x7k2p", false},                  // no name to match
		{"orders-66676bcc6b-x7k2p", "orders-66676bcc6b", false}, // the pod is the shorter
	} {
		if got := ownsPod(c.workload, c.pod); got != c.want {
			t.Errorf("ownsPod(%q, %q) = %v", c.workload, c.pod, got)
		}
	}
}

func execs(namespace, workload string, count float64) Sample {
	return Sample{Labels: map[string]string{"namespace": namespace, "workload": workload}, Value: count}
}

func started(namespace, pod, binary string, count float64) Sample {
	return Sample{Labels: map[string]string{"namespace": namespace, "pod": pod, "binary": binary}, Value: count}
}

// runtimeHub answers the Runtime table's metrics for four rows, and logs what
// their pods started.
func runtimeHub() *countsLoki {
	f := &countsLoki{answer: func(string) ([]Sample, error) {
		return []Sample{
			started("shop", "api-66676bcc6b-x7k2p", "/bin/cat", 40),
			started("shop", "api-66676bcc6b-z4wqd", "/bin/cat", 40),
			started("shop", "api-66676bcc6b-x7k2p", "/bin/grep", 30),
			started("shop", "api-7-66676bcc6b-x7k2p", "/usr/bin/node", 5),
			started("shop", "other-0", "/bin/other", 9),
			started("shop", "api-66676bcc6b-x7k2p", "", 3),
			started("elsewhere", "api-66676bcc6b-x7k2p", "/bin/leak", 99),
		}, nil
	}}
	f.instant = []rule{
		{contains: "last_over_time(artemis_pod_tags", samples: []Sample{{Labels: map[string]string{"namespace": "shop"}}, {Labels: map[string]string{"namespace": "shop.b"}}}},
		{contains: "unless on (cluster, namespace, node, workload, binary)"},
		{contains: `type="PROCESS_EXEC"`, samples: []Sample{execs("shop", "api", 900), execs("shop", "api-7", 50), execs("shop", "redis", 700),
			{Labels: map[string]string{"node": "vm-1", "binary": "/usr/sbin/sshd"}, Value: 12}}},
	}
	return f
}

// The metric counts per workload; the names come from the exec log.
func TestRuntimeProgramsNamesWhatAWorkloadStarted(t *testing.T) {
	f := runtimeHub()
	s := NewService(f)
	day, _ := ParseRange("24h")
	got, err := s.RuntimePrograms(context.Background(), demo, day)
	if err != nil {
		t.Fatal(err)
	}
	// redis only ran its health checks, which the agent does not log, and a
	// host's row names its program itself.
	want := &RuntimePrograms{WindowSeconds: 86400, Workloads: []WorkloadPrograms{
		{Namespace: "shop", Workload: "api", Programs: []NameCount{{Name: "/bin/cat", Count: 80}, {Name: "/bin/grep", Count: 30}}},
		{Namespace: "shop", Workload: "api-7", Programs: []NameCount{{Name: "/usr/bin/node", Count: 5}}},
	}}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("programs = %+v", got)
	}
	if len(f.vectors) != 1 || !strings.Contains(f.vectors[0], `cluster="`+demo.Cluster+`",namespace=~"shop|shop\\.b"`) || !strings.Contains(f.vectors[0], "["+promDuration(24*time.Hour)+"]") {
		t.Fatalf("the log read is %v", f.vectors)
	}

	// Every longer range that ends now reads the same day, once.
	week, _ := ParseRange("7d")
	if got, err = s.RuntimePrograms(context.Background(), demo, week); err != nil || len(got.Workloads) != 2 || len(f.vectors) != 1 {
		t.Fatalf("7 days: %+v, %v, %d log reads", got, err, len(f.vectors))
	}
	short, _ := ParseRange("15m")
	if got, err = s.RuntimePrograms(context.Background(), demo, short); err != nil || got.WindowSeconds != 900 || len(f.vectors) != 2 || !strings.Contains(f.vectors[1], "[15m]") {
		t.Fatalf("15 minutes: %+v, %v, %v", got, err, f.vectors)
	}
	// A range in the past ends then, not now.
	end := time.Now().Add(-26 * time.Hour).Truncate(time.Second)
	past := Range{Key: "abs:then", Duration: 72 * time.Hour, Step: time.Hour, Window: time.Hour, End: end}
	if got, err = s.RuntimePrograms(context.Background(), demo, past); err != nil || got.WindowSeconds != 86400 || len(f.vectors) != 3 || !f.at[2].Equal(end) {
		t.Fatalf("a past range: %+v, %v, read at %v", got, err, f.at)
	}
}

// Opening the Security page must not read the log store: its answer is kept
// warm, and stored in the database.
func TestSecurityAsksTheLogStoreForNothing(t *testing.T) {
	f := runtimeHub()
	s := NewService(f)
	day, _ := ParseRange("24h")
	if got, err := s.Security(context.Background(), demo, day); err != nil || len(got.Runtime) != 4 {
		t.Fatalf("security = %+v, %v", got, err)
	}
	if len(f.vectors) != 0 {
		t.Fatalf("the Security answer read the log store: %v", f.vectors)
	}
	if _, err := s.RuntimePrograms(context.Background(), demo, day); err != nil {
		t.Fatal(err)
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	names := 0
	for key, entry := range s.cache {
		if !strings.HasPrefix(key, "runtime-programs|") {
			continue
		}
		names++
		if _, kept := keptKinds[keptKindOf(entry.value)]; kept {
			t.Errorf("%s is written to the database", key)
		}
		if _, warm := s.warm[key]; warm {
			t.Errorf("%s is kept warm", key)
		}
	}
	if names != 1 {
		t.Fatalf("%d answers of the exec log in the cache", names)
	}
}

func TestRuntimeProgramsWithoutTheLogStore(t *testing.T) {
	f := runtimeHub()
	f.answer = func(string) ([]Sample, error) { return nil, errors.New("log store busy") }
	s := NewService(f)
	day, _ := ParseRange("24h")
	if got, err := s.RuntimePrograms(context.Background(), demo, day); err == nil {
		t.Fatalf("a failed log read passed for nothing logged: %+v", got)
	}
	if got, err := s.Security(context.Background(), demo, day); err != nil || len(got.Runtime) != 4 {
		t.Fatalf("the page did not stand without the log store: %+v, %v", got, err)
	}
	if _, err := NewService(&fakeQuerier{}).RuntimePrograms(context.Background(), demo, day); !errors.Is(err, ErrLogsUnavailable) {
		t.Fatalf("no log store: %v", err)
	}
}

// A tool that unpacks itself under a new name for every run is one program,
// not hundreds.
func TestRuntimeProgramsJoinGeneratedNames(t *testing.T) {
	got := programsByWorkload([]RuntimeRow{{Namespace: "shop", Workload: "api"}}, []Sample{
		started("shop", "api-0", "/tmp/yarn--1797763198302-0.21441934380842653/node", 1),
		started("shop", "api-0", "/tmp/yarn--1797763554190-0.3817380910263337/node", 2),
		started("shop", "api-0", "/tmp/0b5f0c4e-6d0f-4c53-9f0e-2f4b1c7a9d11/run", 4),
		started("shop", "api-0", "/tmp/12345678-6d0f-4c53-9f0e-2f4b1c7a9d11/run", 4),
		started("shop", "api-0", "/usr/lib/python3.12/site-packages/playwright-1091/driver/node", 7),
		started("shop", "api-0", "/proc/self/fd/6", 6),
	})
	want := []NameCount{{Name: "/tmp/*/run", Count: 8}, {Name: "/usr/lib/python3.12/site-packages/playwright-1091/driver/node", Count: 7},
		{Name: "/proc/self/fd/6", Count: 6}, {Name: "/tmp/yarn--*/node", Count: 3}}
	if len(got) != 1 || !reflect.DeepEqual(got[0].Programs, want) {
		t.Fatalf("programs = %+v", got)
	}
}

func TestRuntimeProgramsAreCapped(t *testing.T) {
	samples := []Sample{}
	for i := range maxPrograms + 3 {
		samples = append(samples, started("shop", "api-0", "/bin/p"+strconv.Itoa(i), float64(i+1)))
	}
	got := programsByWorkload([]RuntimeRow{{Namespace: "shop", Workload: "api"}}, samples)
	if len(got) != 1 || len(got[0].Programs) != maxPrograms || got[0].More != 3 || got[0].Programs[0].Name != "/bin/p"+strconv.Itoa(maxPrograms+2) {
		t.Fatalf("programs = %+v", got)
	}
}
