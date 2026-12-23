package artemis

import (
	"strings"
	"testing"
)

func TestKubeEventsJoinCountsAndScope(t *testing.T) {
	pod := map[string]string{"cluster": "c", "namespace": "app", "pod": "api-1", "object_kind": "Pod", "object_name": "api-1", "reason": "BackOff", "type": "Warning", "message": "Back-off restarting"}
	rs := map[string]string{"cluster": "c", "namespace": "app", "object_kind": "ReplicaSet", "object_name": "api-7d", "reason": "FailedCreate", "type": "Warning", "message": "quota"}
	old := map[string]string{"cluster": "c", "namespace": "app", "object_kind": "Deployment", "object_name": "api", "reason": "ScalingReplicaSet", "type": "Normal", "message": "Scaled"}
	events := kubeEvents(map[string][]Sample{
		"k8s_pod_seen": {{Labels: pod, Value: 2000}}, "k8s_pod_count": {{Labels: pod, Value: 4}},
		"k8s_obj_seen": {{Labels: rs, Value: 1500}, {Labels: old, Value: 900}},
	}, 1000)
	if len(events) != 2 {
		t.Fatalf("events = %+v", events)
	}
	if events[0].Pod != "api-1" || events[0].Severity != "warn" || events[0].Detail != "Back-off restarting (4×)" || events[0].Kind != "k8s" {
		t.Fatalf("pod event = %+v", events[0])
	}
	if events[1].Pod != "" || events[1].Severity != "bad" || events[1].Title != "ReplicaSet api-7d FailedCreate" {
		t.Fatalf("object event = %+v", events[1])
	}
}

func TestKubeEventQueriesAreScoped(t *testing.T) {
	w := Workspace{Cluster: "shop-k3s", Project: "p"}
	for name, q := range kubeEventQueries(w, Range{Duration: 3600e9}, false) {
		if !strings.Contains(q, "artemis_pod_tags") || !strings.Contains(q, `cluster="shop-k3s"`) {
			t.Fatalf("%s is not scoped: %s", name, q)
		}
		if strings.HasPrefix(name, "k8s_pod") != strings.Contains(q, `object_kind="Pod"`) {
			t.Fatalf("%s has the wrong kind filter: %s", name, q)
		}
	}
}
