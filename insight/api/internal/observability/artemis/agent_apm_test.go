package artemis

import (
	"reflect"
	"testing"
)

func TestApmWorkloadsFollowOverridesThenDetection(t *testing.T) {
	policy := ApmPolicy{
		Namespaces: []string{"shop"},
		Overrides: map[string]string{
			"shop/Deployment/web":    ApmNode,   // named although nothing was detected
			"shop/Deployment/report": ApmOff,    // detected, but turned off
			"shop/Deployment/legacy": ApmDotnet, // overrides what was detected
			"other/Deployment/api":   ApmJava,   // namespace not on
		},
	}
	detected := []DetectedRuntime{
		{Namespace: "shop", Kind: "Deployment", Name: "orders", Container: "app", Runtime: "java"},
		{Namespace: "shop", Kind: "Deployment", Name: "orders", Container: "sidecar", Runtime: "python"},
		{Namespace: "shop", Kind: "Deployment", Name: "report", Container: "app", Runtime: "python"},
		{Namespace: "shop", Kind: "Deployment", Name: "legacy", Container: "app", Runtime: "java"},
		{Namespace: "shop", Kind: "Job", Name: "nightly", Container: "app", Runtime: "java"},
		{Namespace: "shop", Kind: "StatefulSet", Name: "search", Container: "app", Runtime: "go"},
		{Namespace: "other", Kind: "Deployment", Name: "api", Container: "app", Runtime: "java"},
	}
	got := ApmWorkloads(policy, detected)
	want := []ApmWorkload{
		{Namespace: "shop", Kind: "Deployment", Name: "legacy", Language: ApmDotnet, Source: ApmSourceOverride},
		{Namespace: "shop", Kind: "Deployment", Name: "orders", Language: ApmJava, Source: ApmSourceDetected},
		{Namespace: "shop", Kind: "Deployment", Name: "web", Language: ApmNode, Source: ApmSourceOverride},
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("got %+v", got)
	}
	if got := ApmWorkloads(ApmPolicy{}, detected); len(got) != 0 {
		t.Fatalf("no namespace on, got %+v", got)
	}
}

func TestNormalizeApmPolicy(t *testing.T) {
	ns, over, err := NormalizeApmPolicy([]string{" shop ", "api", "shop", ""}, map[string]string{
		"shop/Deployment/web": "auto", "shop/StatefulSet/db": "off", "api/DaemonSet/x": "python",
	})
	if err != nil || !reflect.DeepEqual(ns, []string{"api", "shop"}) || !reflect.DeepEqual(over, map[string]string{"shop/StatefulSet/db": "off", "api/DaemonSet/x": "python"}) {
		t.Fatalf("got %v %v %v", ns, over, err)
	}
	for _, bad := range []map[string]string{
		{"shop/Job/x": "java"}, {"shop/Deployment/x": "rust"}, {"shop/Deployment": "java"}, {"Shop/Deployment/x": "java"},
	} {
		if _, _, err := NormalizeApmPolicy([]string{"shop"}, bad); err != ErrInvalidApmPolicy {
			t.Errorf("%v accepted", bad)
		}
	}
	if _, _, err := NormalizeApmPolicy([]string{"kube_system"}, nil); err != ErrInvalidApmPolicy {
		t.Error("bad namespace accepted")
	}
}

func TestWorkloadRuntimesJoinOwners(t *testing.T) {
	q := &fakeQuerier{instant: []rule{
		{contains: "artemis_container_runtime", samples: []Sample{
			{Labels: map[string]string{"namespace": "shop", "pod": "orders-7d4b9c8f6-abcde", "container": "app", "runtime": "java"}, Value: 1},
			{Labels: map[string]string{"namespace": "shop", "pod": "orphan", "container": "app", "runtime": "java"}, Value: 1},
		}},
		{contains: "artemis_pod_owner", samples: []Sample{
			{Labels: map[string]string{"namespace": "shop", "pod": "orders-7d4b9c8f6-abcde", "owner_kind": "ReplicaSet", "owner_name": "orders-7d4b9c8f6"}, Value: 1},
			{Labels: map[string]string{"namespace": "shop", "pod": "orphan"}, Value: 1},
		}},
	}}
	got, err := NewService(q).WorkloadRuntimes(t.Context(), "shop-prod")
	want := []DetectedRuntime{{Namespace: "shop", Kind: "Deployment", Name: "orders", Container: "app", Runtime: "java"}}
	if err != nil || !reflect.DeepEqual(got, want) {
		t.Fatalf("got %+v %v", got, err)
	}
}

func TestNextApmRestartWaitsForTheControllerThenTakesTheQueueInOrder(t *testing.T) {
	q := []ApmRestart{{Namespace: "a", Kind: "Deployment", Name: "x"}, {Namespace: "a", Kind: "Deployment", Name: "y"}}
	current := &ApmRestart{ID: 4, Namespace: "a", Kind: "Deployment", Name: "w"}
	three, four := int64(3), int64(4)
	if got, rest, moved := NextApmRestart(current, &three, q); moved || got != current || len(rest) != 2 {
		t.Fatalf("moved while 4 is pending: %+v %+v", got, rest)
	}
	got, rest, moved := NextApmRestart(current, &four, q)
	if !moved || got.ID != 5 || got.Name != "x" || len(rest) != 1 || rest[0].Name != "y" {
		t.Fatalf("after 4 is done: %+v %+v", got, rest)
	}
	if got, _, moved := NextApmRestart(nil, nil, q); !moved || got.ID != 1 {
		t.Fatalf("first restart of a cluster: %+v", got)
	}
	if got, _, moved := NextApmRestart(current, &four, nil); moved || got != current {
		t.Fatalf("empty queue: %+v", got)
	}
}
