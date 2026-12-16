package artemis

import "testing"

func TestSpanPods(t *testing.T) {
	rows := []VersionRow{{Service: "content", Version: "2.0.2"}, {Service: "content", Version: "2.2.0"}, {Service: "content", Version: "old"}}
	serving := []Sample{
		{Labels: map[string]string{"service_name": "content", "service_version": "2.0.2", "k8s_namespace_name": "uat"}},
		{Labels: map[string]string{"service_name": "content", "service_version": "2.2.0", "k8s_namespace_name": "sit"}},
		{Labels: map[string]string{"service_name": "content", "service_version": "2.2.0", "k8s_namespace_name": "dev"}},
		{Labels: map[string]string{"service_name": "content", "service_version": "old", "k8s_namespace_name": "dev"}},
	}
	podsIn := map[string]map[string]int{"content": {"uat": 1, "sit": 2, "dev": 5}}
	spanPods(rows, serving, podsIn)
	if rows[0].Pods == nil || *rows[0].Pods != 1 {
		t.Errorf("2.0.2 pods = %v, want 1", rows[0].Pods)
	}
	if rows[1].Pods == nil || *rows[1].Pods != 2 {
		t.Errorf("2.2.0 pods = %v, want 2 (dev mid-rollout is left out)", rows[1].Pods)
	}
	if rows[2].Pods != nil {
		t.Errorf("old pods = %v, want unknown", *rows[2].Pods)
	}
}
