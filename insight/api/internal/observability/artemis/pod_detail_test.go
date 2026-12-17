package artemis

import (
	"context"
	"strings"
	"testing"
)

func TestPodDetail(t *testing.T) {
	f := &fakeQuerier{instant: []rule{
		{contains: "artemis_pod_tags", samples: []Sample{{Labels: map[string]string{"node": "n1"}, Value: 1}}},
		{contains: "kube_pod_owner", samples: []Sample{{Labels: map[string]string{"owner_kind": "ReplicaSet", "owner_name": "orders-7c9d8f6b5"}, Value: 1}}},
		{contains: "kube_pod_container_info", samples: []Sample{{Labels: map[string]string{"container": "app", "image_spec": "registry.example.com/shop/orders:1.4@sha256:" + strings.Repeat("a", 64), "image_id": "registry.example.com/shop/orders@sha256:" + strings.Repeat("b", 64)}, Value: 1}}},
		{contains: "last_terminated_reason", samples: []Sample{{Labels: map[string]string{"container": "app", "reason": "OOMKilled"}, Value: 1}}},
		{contains: "last_terminated_exitcode", samples: []Sample{{Labels: map[string]string{"container": "app"}, Value: 137}}},
		{contains: "waiting_reason", samples: []Sample{{Labels: map[string]string{"container": "app", "reason": "CrashLoopBackOff"}, Value: 1}}},
		{contains: "kube_pod_container_resource_limits", samples: []Sample{{Labels: map[string]string{"container": "app", "resource": "memory"}, Value: 256e6}}},
		{contains: "cfs_throttled_periods_total", samples: []Sample{{Labels: map[string]string{"container": "app"}, Value: 42}}},
		{contains: "count by (interface)", samples: []Sample{{Labels: map[string]string{"interface": "ens5"}, Value: 1}}},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).PodDetailOf(context.Background(), demo, r, "shop", "orders-7c9d8f6b5-x2k4q")
	if err != nil {
		t.Fatal(err)
	}
	if got.Workload != "orders" || got.WorkloadKind != "Deployment" || got.Node != "n1" || !got.HostNetwork {
		t.Fatalf("pod = %+v", got)
	}
	c := got.Containers[0]
	if c.Image != "shop/orders:1.4" || c.ImageID != "sha256:"+strings.Repeat("b", 64) || c.State != "waiting" || c.Reason != "CrashLoopBackOff" ||
		c.LastReason != "OOMKilled" || *c.LastExitCode != 137 || *c.MemoryLimit != 256e6 || *c.ThrottledPct != 42 {
		t.Fatalf("container = %+v", c)
	}
	for _, expr := range f.asked {
		if !strings.Contains(expr, `cluster="shop-k3s"`) {
			t.Errorf("query not pinned to the workspace's cluster: %s", expr)
		}
	}
	if _, err := NewService(&fakeQuerier{}).PodDetailOf(context.Background(), demo, r, "shop", "x"); err != ErrNotFound {
		t.Fatalf("foreign pod err = %v", err)
	}
}
