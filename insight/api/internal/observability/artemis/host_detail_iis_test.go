package artemis

import (
	"context"
	"os"
	"strings"
	"testing"
)

func TestWindowsHostDetailReadsIISAndServices(t *testing.T) {
	f := &fakeQuerier{instant: []rule{
		{contains: "max(windows_os_info", samples: []Sample{{Value: 1}}},
		{contains: "(product, version, build_number) (windows_os_info", samples: []Sample{labelled(1, "product", "Windows Server 2022 Standard", "version", "21H2", "build_number", "20348")}},
		{contains: "windows_iis_requests_total", samples: []Sample{labelled(12.5, "site", "Default Web Site"), labelled(3, "site", "api")}},
		{contains: "windows_iis_current_connections", samples: []Sample{labelled(7, "site", "api")}},
		{contains: "windows_iis_current_application_pool_state", samples: []Sample{labelled(1, "app", "DefaultAppPool", "state", "Running"), labelled(1, "app", "api", "state", "Stopped")}},
		{contains: "windows_iis_total_worker_process_failures", samples: []Sample{labelled(2.2, "app", "api")}},
		{contains: "windows_service_state", samples: []Sample{labelled(1, "name", "w3svc", "state", "running"), labelled(1, "name", "was", "state", "stopped")}},
		{contains: "max by (volume) (windows_logical_disk_size_bytes", samples: []Sample{labelled(100, "volume", "C:")}},
		{contains: "max by (volume) (windows_logical_disk_free_bytes", samples: []Sample{labelled(25, "volume", "C:")}},
		{contains: "windows_cpu_time_total", samples: []Sample{labelled(70, "mode", "idle")}},
		{contains: "windows_system_system_up_time", samples: []Sample{labelled(1, "node", "web01")}},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).HostDetailOf(context.Background(), demo, r, "web01")
	if err != nil {
		t.Fatal(err)
	}
	if got.Platform != "windows" || got.OS != "Windows Server 2022 Standard" || got.Kernel != "21H2 (build 20348)" {
		t.Fatalf("os = %q %q %q", got.Platform, got.OS, got.Kernel)
	}
	if got.CPUPct == nil || *got.CPUPct != 30 {
		t.Fatalf("cpu = %v", got.CPUPct)
	}
	if len(got.Filesystems) != 1 || got.Filesystems[0].Mountpoint != "C:" || *got.Filesystems[0].UsedPct != 75 {
		t.Fatalf("filesystems = %+v", got.Filesystems)
	}
	if got.IIS == nil || len(got.IIS.Sites) != 2 || got.IIS.Sites[1].Site != "api" || *got.IIS.Sites[1].Connections != 7 {
		t.Fatalf("iis sites = %+v", got.IIS)
	}
	if len(got.IIS.Pools) != 2 || got.IIS.Pools[1].State != "Stopped" || *got.IIS.Pools[1].Failures != 2 {
		t.Fatalf("pools = %+v", got.IIS.Pools)
	}
	if len(got.Services) != 2 || got.Services[1].Name != "was" || got.Services[1].State != "stopped" {
		t.Fatalf("services = %+v", got.Services)
	}
	for _, expr := range f.asked {
		if strings.Contains(expr, "windows_") && !strings.Contains(expr, `node="web01"`) {
			t.Errorf("query is not pinned to the host: %s", expr)
		}
	}
	if out := os.Getenv("ARTEMIS_DUMP_QUERIES"); out != "" {
		_ = os.WriteFile(out, []byte(strings.Join(f.asked, "\n")+"\n"), 0o644)
	}
}
