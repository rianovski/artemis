package artemis

import (
	"context"
	"fmt"
	"math"
	"sort"
	"time"
)

// Phase 18: a Windows Server's host page from windows_exporter's names (the
// Artemis Sensor on Windows sends them), with its IIS sites and application
// pools; and a Linux VM's Docker containers (cAdvisor's names, no pod).

// HostIIS is IIS on one Windows Server.
type HostIIS struct {
	Sites []HostIISSite `json:"sites"`
	Pools []HostIISPool `json:"pools"`
	// Requests per second by site over the range.
	Requests []NamedSeries `json:"requests"`
}

// HostIISSite is one IIS site.
type HostIISSite struct {
	Site          string   `json:"site"`
	RequestsPerS  *float64 `json:"requests_per_sec"`
	NotFoundPerS  *float64 `json:"not_found_per_sec"`
	Connections   *float64 `json:"connections"`
	ReceivedBps   *float64 `json:"received_bps"`
	SentBps       *float64 `json:"sent_bps"`
	LockedErrPerS *float64 `json:"locked_errors_per_sec"`
}

// HostIISPool is one application pool.
type HostIISPool struct {
	App      string   `json:"app"`
	State    string   `json:"state"`
	Workers  *float64 `json:"workers"`
	Recycles *float64 `json:"recycles"`
	Failures *float64 `json:"failures"`
	Queue    *float64 `json:"queue"`
	UptimeS  *float64 `json:"uptime_sec"`
}

// HostContainer is one Docker container on a VM.
type HostContainer struct {
	Name        string   `json:"name"`
	Image       string   `json:"image"`
	CPUCores    *float64 `json:"cpu_cores"`
	MemoryBytes *float64 `json:"memory_bytes"`
	OOMKills    *float64 `json:"oom_kills"`
}

// HostService is one watched Windows service.
type HostService struct {
	Name  string `json:"name"`
	State string `json:"state"`
}

// dockerContainers lists a VM's Docker containers (no pod label).
func (s *Service) dockerContainers(ctx context.Context, w Workspace, r Range, node string) []HostContainer {
	sel := nodeSelector(w, "node="+quote(node), `image!=""`, `pod=""`, `container!=""`)
	b := s.newBatch(ctx, r)
	by := "container, image"
	b.instant("cpu", fmt.Sprintf(`sum by (%s) (%s)`, by, rateExpr("container_cpu_usage_seconds_total", sel, 5*time.Minute)))
	b.instant("mem", fmt.Sprintf(`max by (%s) (container_memory_working_set_bytes%s)`, by, sel))
	b.instant("oom", fmt.Sprintf(`max by (%s) (increase(container_oom_events_total%s[%s]))`, by, sel, promDuration(r.Duration)))
	if err := b.wait(); err != nil {
		return []HostContainer{}
	}
	key := func(l map[string]string) string { return l["container"] + "\x00" + l["image"] }
	values := func(name string) map[string]float64 {
		m := map[string]float64{}
		for _, sample := range b.samples[name] {
			m[key(sample.Labels)] = sample.Value
		}
		return m
	}
	cpu, oom := values("cpu"), values("oom")
	out := []HostContainer{}
	for _, sample := range b.samples["mem"] {
		k := key(sample.Labels)
		c := HostContainer{Name: sample.Labels["container"], Image: sample.Labels["image"], MemoryBytes: number(sample.Value), CPUCores: lookup(cpu, k)}
		if v, ok := oom[k]; ok {
			c.OOMKills = number(math.Round(v))
		}
		out = append(out, c)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Name < out[j].Name })
	return out
}

// windowsHostDetail fills out (owned, a Windows Server) from windows_exporter's names.
func (s *Service) windowsHostDetail(ctx context.Context, w Workspace, r Range, node string, out *HostDetail) error {
	one := nodeSelector(w, "node="+quote(node))
	sel := func(extra ...string) string {
		return nodeSelector(w, append([]string{"node=" + quote(node)}, extra...)...)
	}
	cur, win := 5*time.Minute, r.Window
	disk := sel(`volume!~"HarddiskVolume.*"`)
	nic := sel(`nic!~".*(Loopback|isatap|Teredo).*"`)
	b := s.newBatch(ctx, r)
	b.instant("modes", fmt.Sprintf(`100 * avg by (mode) (%s)`, rateExpr("windows_cpu_time_total", one, cur)))
	b.instant("cores", fmt.Sprintf(`max(windows_cs_logical_processors%s)`, one))
	for _, n := range []string{"windows_cs_physical_memory_bytes", "windows_memory_available_bytes", "windows_memory_cache_bytes",
		"windows_system_processor_queue_length", "windows_system_threads", "windows_os_processes"} {
		b.instant(n, fmt.Sprintf(`max(%s%s)`, n, one))
	}
	b.instant("uptime", fmt.Sprintf(`time() - max(windows_system_system_up_time%s)`, one))
	b.instant("ctx", fmt.Sprintf(`max(%s)`, rateExpr("windows_system_context_switches_total", one, cur)))
	b.instant("os", fmt.Sprintf(`max by (product, version, build_number) (windows_os_info%s)`, one))
	b.instant("fs_size", fmt.Sprintf(`max by (volume) (windows_logical_disk_size_bytes%s)`, disk))
	b.instant("fs_free", fmt.Sprintf(`max by (volume) (windows_logical_disk_free_bytes%s)`, disk))
	b.instant("fs_full", fmt.Sprintf(`max by (volume) ((windows_logical_disk_free_bytes%s / -deriv(windows_logical_disk_free_bytes%s[6h])) > 0) / 86400`, disk, disk))
	b.instant("d_read", fmt.Sprintf(`sum by (volume) (%s)`, rateExpr("windows_logical_disk_read_bytes_total", disk, cur)))
	b.instant("d_write", fmt.Sprintf(`sum by (volume) (%s)`, rateExpr("windows_logical_disk_write_bytes_total", disk, cur)))
	b.instant("d_busy", fmt.Sprintf(`clamp(100 * (1 - sum by (volume) (%s)), 0, 100)`, rateExpr("windows_logical_disk_idle_seconds_total", disk, cur)))
	for name, metric := range map[string]string{"rx": "windows_net_bytes_received_total", "tx": "windows_net_bytes_sent_total",
		"rx_err": "windows_net_packets_received_errors_total", "tx_err": "windows_net_packets_outbound_errors_total",
		"rx_drop": "windows_net_packets_received_discarded_total", "tx_drop": "windows_net_packets_outbound_discarded_total"} {
		b.instant(name, fmt.Sprintf(`sum by (nic) (%s)`, rateExpr(metric, nic, cur)))
	}
	b.instant("services", fmt.Sprintf(`max by (name, state) (windows_service_state%s == 1)`, one))
	// IIS.
	b.instant("iis_req", fmt.Sprintf(`sum by (site) (%s)`, rateExpr("windows_iis_requests_total", one, cur)))
	b.instant("iis_404", fmt.Sprintf(`sum by (site) (%s)`, rateExpr("windows_iis_not_found_errors_total", one, cur)))
	b.instant("iis_locked", fmt.Sprintf(`sum by (site) (%s)`, rateExpr("windows_iis_locked_errors_total", one, cur)))
	b.instant("iis_conn", fmt.Sprintf(`max by (site) (windows_iis_current_connections%s)`, one))
	b.instant("iis_rx", fmt.Sprintf(`sum by (site) (%s)`, rateExpr("windows_iis_received_bytes_total", one, cur)))
	b.instant("iis_tx", fmt.Sprintf(`sum by (site) (%s)`, rateExpr("windows_iis_sent_bytes_total", one, cur)))
	b.instant("pool_state", fmt.Sprintf(`max by (app, state) (windows_iis_current_application_pool_state%s == 1)`, one))
	b.instant("pool_workers", fmt.Sprintf(`max by (app) (windows_iis_current_worker_processes%s)`, one))
	b.instant("pool_recycles", fmt.Sprintf(`max by (app) (increase(windows_iis_total_application_pool_recycles%s[%s]))`, one, promDuration(r.Duration)))
	b.instant("pool_failures", fmt.Sprintf(`max by (app) (increase(windows_iis_total_worker_process_failures%s[%s]))`, one, promDuration(r.Duration)))
	b.instant("pool_queue", fmt.Sprintf(`max by (app) (windows_iis_request_queue_size%s)`, one))
	b.instant("pool_start", fmt.Sprintf(`time() - max by (app) (windows_iis_current_application_pool_start_time%s)`, one))

	b.rangeQuery("s_modes", fmt.Sprintf(`100 * avg by (mode) (%s)`, rateExpr("windows_cpu_time_total", sel(`mode!="idle"`), win)))
	b.rangeQuery("s_mem", fmt.Sprintf(`label_replace(max(windows_cs_physical_memory_bytes%s) - max(windows_memory_available_bytes%s), "kind", "used", "", "") or label_replace(max(windows_memory_cache_bytes%s), "kind", "cached", "", "")`, one, one, one))
	b.rangeQuery("s_net", fmt.Sprintf(`label_replace(sum(%s), "dir", "received", "", "") or label_replace(sum(%s), "dir", "sent", "", "")`,
		rateExpr("windows_net_bytes_received_total", nic, win), rateExpr("windows_net_bytes_sent_total", nic, win)))
	b.rangeQuery("s_disk", fmt.Sprintf(`label_replace(sum(%s), "dir", "read", "", "") or label_replace(sum(%s), "dir", "written", "", "")`,
		rateExpr("windows_logical_disk_read_bytes_total", disk, win), rateExpr("windows_logical_disk_write_bytes_total", disk, win)))
	b.rangeQuery("s_load", fmt.Sprintf(`label_replace(max(windows_system_processor_queue_length%s), "kind", "processor queue", "", "") or label_replace(max(windows_cs_logical_processors%s), "kind", "cores", "", "")`, one, one))
	b.rangeQuery("s_fs", fmt.Sprintf(`max by (volume) (100 * (1 - windows_logical_disk_free_bytes%s / windows_logical_disk_size_bytes%s))`, disk, disk))
	b.rangeQuery("s_iis", fmt.Sprintf(`sum by (site) (%s)`, rateExpr("windows_iis_requests_total", one, win)))
	if err := b.wait(); err != nil {
		return err
	}
	scalar := func(name string) *float64 {
		if len(b.samples[name]) == 0 {
			return nil
		}
		return number(b.samples[name][0].Value)
	}
	out.Platform = "windows"
	for _, sample := range b.samples["os"] {
		out.OS = sample.Labels["product"]
		out.Kernel = sample.Labels["version"]
		if build := sample.Labels["build_number"]; build != "" {
			out.Kernel = fmt.Sprintf("%s (build %s)", out.Kernel, build)
		}
	}
	modes := byLabel(b.samples["modes"], "mode")
	if idle, ok := modes["idle"]; ok {
		out.CPUPct = number(math.Max(0, math.Min(100, 100-idle)))
	}
	out.Cores = scalar("cores")
	out.MemoryTotal, out.MemoryCached = scalar("windows_cs_physical_memory_bytes"), scalar("windows_memory_cache_bytes")
	if t, a := out.MemoryTotal, scalar("windows_memory_available_bytes"); t != nil && a != nil {
		out.MemoryUsed = number(*t - *a)
	}
	out.Load1 = scalar("windows_system_processor_queue_length")
	out.UptimeSec, out.ContextSwitch = scalar("uptime"), scalar("ctx")
	out.Processes, out.Threads = scalar("windows_os_processes"), scalar("windows_system_threads")

	vol := func(name string) map[string]float64 { return byLabel(b.samples[name], "volume") }
	free, full := vol("fs_free"), vol("fs_full")
	for _, sample := range b.samples["fs_size"] {
		v := sample.Labels["volume"]
		f := HostFilesystem{Mountpoint: v, Device: v, FSType: "NTFS", SizeBytes: number(sample.Value), AvailBytes: lookup(free, v)}
		if a, ok := free[v]; ok && sample.Value > 0 {
			f.UsedPct = number(100 * (1 - a/sample.Value))
		}
		if d, ok := full[v]; ok && d < 365 {
			f.DaysToFull = number(d)
		}
		out.Filesystems = append(out.Filesystems, f)
	}
	sort.Slice(out.Filesystems, func(i, j int) bool { return out.Filesystems[i].Mountpoint < out.Filesystems[j].Mountpoint })
	dev := func(name string) map[string]float64 { return byLabel(b.samples[name], "nic") }
	rx, tx, rxe, txe, rxd, txd := dev("rx"), dev("tx"), dev("rx_err"), dev("tx_err"), dev("rx_drop"), dev("tx_drop")
	for _, d := range sortedDevices(rx, tx) {
		out.Interfaces = append(out.Interfaces, HostInterface{Device: d, RxBps: lookup(rx, d), TxBps: lookup(tx, d), RxErrors: lookup(rxe, d), TxErrors: lookup(txe, d), RxDrops: lookup(rxd, d), TxDrops: lookup(txd, d)})
	}
	rd, wr, busy := vol("d_read"), vol("d_write"), vol("d_busy")
	for _, d := range sortedDevices(rd, wr, busy) {
		out.Disks = append(out.Disks, HostDisk{Device: d, ReadBps: lookup(rd, d), WriteBps: lookup(wr, d), BusyPct: lookup(busy, d)})
	}
	out.Services = []HostService{}
	for _, sample := range b.samples["services"] {
		out.Services = append(out.Services, HostService{Name: sample.Labels["name"], State: sample.Labels["state"]})
	}
	sort.Slice(out.Services, func(i, j int) bool { return out.Services[i].Name < out.Services[j].Name })

	site := func(name string) map[string]float64 { return byLabel(b.samples[name], "site") }
	req, nf, locked, conn, irx, itx := site("iis_req"), site("iis_404"), site("iis_locked"), site("iis_conn"), site("iis_rx"), site("iis_tx")
	iis := &HostIIS{Sites: []HostIISSite{}, Pools: []HostIISPool{}}
	for _, name := range sortedDevices(req, conn) {
		iis.Sites = append(iis.Sites, HostIISSite{Site: name, RequestsPerS: lookup(req, name), NotFoundPerS: lookup(nf, name), Connections: lookup(conn, name),
			ReceivedBps: lookup(irx, name), SentBps: lookup(itx, name), LockedErrPerS: lookup(locked, name)})
	}
	app := func(name string) map[string]float64 { return byLabel(b.samples[name], "app") }
	workers, recycles, failures, queue, started := app("pool_workers"), app("pool_recycles"), app("pool_failures"), app("pool_queue"), app("pool_start")
	states := map[string]string{}
	for _, sample := range b.samples["pool_state"] {
		states[sample.Labels["app"]] = sample.Labels["state"]
	}
	stateNames := map[string]float64{}
	for a := range states {
		stateNames[a] = 1
	}
	for _, a := range sortedDevices(stateNames, workers) {
		p := HostIISPool{App: a, State: states[a], Workers: lookup(workers, a), Recycles: lookup(recycles, a), Queue: lookup(queue, a), UptimeS: lookup(started, a)}
		if f, ok := failures[a]; ok {
			p.Failures = number(math.Round(f))
		}
		if r, ok := recycles[a]; ok {
			p.Recycles = number(math.Round(r))
		}
		iis.Pools = append(iis.Pools, p)
	}
	iis.Requests = named(b.series["s_iis"], "site", 1)
	if len(iis.Sites) > 0 || len(iis.Pools) > 0 {
		out.IIS = iis
	}
	out.CPUModes = named(b.series["s_modes"], "mode", 1)
	out.Memory = named(b.series["s_mem"], "kind", 1)
	out.Network = named(b.series["s_net"], "dir", 1)
	out.DiskIO = named(b.series["s_disk"], "dir", 1)
	out.Load = named(b.series["s_load"], "kind", 1)
	out.DiskUsage = named(b.series["s_fs"], "volume", 1)
	return nil
}
