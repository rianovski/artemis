package artemis

import (
	"context"
	"fmt"
	"math"
	"sort"
	"time"
)

// Observability phase 13.7: one host complete — its CPU by mode, memory by
// kind, every filesystem, network interface and disk, kernel counters that
// explain a slow or failing node (OOM kills, CPU pressure, TCP retransmits,
// open files). The host must be one of the workspace's (hostScope); every
// query is then pinned to that node.

// HostDetail is one host of a workspace.
type HostDetail struct {
	Workspace   Workspace `json:"workspace"`
	Node        string    `json:"node"`
	Range       string    `json:"range"`
	GeneratedAt time.Time `json:"generated_at"`
	Kernel      string    `json:"kernel"`
	OS          string    `json:"os"`

	Cores             *float64 `json:"cores"`
	CPUPct            *float64 `json:"cpu_pct"`
	IOWaitPct         *float64 `json:"iowait_pct"`
	StealPct          *float64 `json:"steal_pct"`
	CPUPressurePct    *float64 `json:"cpu_pressure_pct"`
	MemoryPressurePct *float64 `json:"memory_pressure_pct"`
	IOPressurePct     *float64 `json:"io_pressure_pct"`
	ConntrackPct      *float64 `json:"conntrack_pct"`
	Load1             *float64 `json:"load1"`
	Load5             *float64 `json:"load5"`
	Load15            *float64 `json:"load15"`
	MemoryTotal       *float64 `json:"memory_total_bytes"`
	MemoryUsed        *float64 `json:"memory_used_bytes"`
	MemoryCached      *float64 `json:"memory_cached_bytes"`
	MemoryBuffers     *float64 `json:"memory_buffers_bytes"`
	SwapTotal         *float64 `json:"swap_total_bytes"`
	SwapUsed          *float64 `json:"swap_used_bytes"`
	OOMKills          *float64 `json:"oom_kills"`
	UptimeSec         *float64 `json:"uptime_sec"`
	TCPEstablished    *float64 `json:"tcp_established"`
	RetransPct        *float64 `json:"retrans_pct"`
	FilesOpen         *float64 `json:"files_open"`
	FilesMax          *float64 `json:"files_max"`
	ContextSwitch     *float64 `json:"context_switches_per_sec"`

	Filesystems []HostFilesystem `json:"filesystems"`
	Interfaces  []HostInterface  `json:"interfaces"`
	Disks       []HostDisk       `json:"disks"`

	// Platform is "linux" or "windows" (phase 18). A Windows Server also
	// lists its watched services and IIS; a Linux VM its Docker containers.
	Platform   string          `json:"platform"`
	Processes  *float64        `json:"processes,omitempty"`
	Threads    *float64        `json:"threads,omitempty"`
	Services   []HostService   `json:"services,omitempty"`
	IIS        *HostIIS        `json:"iis,omitempty"`
	Containers []HostContainer `json:"containers"`

	CPUModes  []NamedSeries `json:"cpu_modes"`
	Memory    []NamedSeries `json:"memory"`
	Network   []NamedSeries `json:"network"`
	DiskIO    []NamedSeries `json:"disk_io"`
	Load      []NamedSeries `json:"load"`
	DiskUsage []NamedSeries `json:"disk_usage"`
	// Pending names the parts still being read: charts.
	Pending []string `json:"pending,omitempty"`
}

// HostFilesystem is one mounted filesystem.
type HostFilesystem struct {
	Mountpoint string   `json:"mountpoint"`
	Device     string   `json:"device"`
	FSType     string   `json:"fstype"`
	SizeBytes  *float64 `json:"size_bytes"`
	AvailBytes *float64 `json:"avail_bytes"`
	UsedPct    *float64 `json:"used_pct"`
	InodesPct  *float64 `json:"inodes_used_pct"`
	DaysToFull *float64 `json:"days_to_full"`
	ReadOnly   bool     `json:"read_only"`
}

// HostInterface is one physical or primary network interface.
type HostInterface struct {
	Device   string   `json:"device"`
	RxBps    *float64 `json:"rx_bps"`
	TxBps    *float64 `json:"tx_bps"`
	RxErrors *float64 `json:"rx_errors_per_sec"`
	TxErrors *float64 `json:"tx_errors_per_sec"`
	RxDrops  *float64 `json:"rx_drops_per_sec"`
	TxDrops  *float64 `json:"tx_drops_per_sec"`
}

// HostDisk is one block device.
type HostDisk struct {
	Device   string   `json:"device"`
	ReadBps  *float64 `json:"read_bps"`
	WriteBps *float64 `json:"write_bps"`
	BusyPct  *float64 `json:"busy_pct"`
}

// Block devices that are not disks of their own.
const realDisks = `device!~"loop.*|ram.*|dm-.*|sr.*|nbd.*|zram.*"`

// HostDetailOf returns one host of the workspace; ErrNotFound when the host
// is not the workspace's.
func (s *Service) HostDetailOf(ctx context.Context, w Workspace, r Range, node string) (*HostDetail, error) {
	if !ValidLabel(node) {
		return nil, ErrNotFound
	}
	key := fmt.Sprintf("host-detail|%s|%s|%s", w.Key(), r.Key, node)
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.hostDetailRead(ctx, w, r, node) })
	if err != nil {
		return nil, err
	}
	return value.(*HostDetail), nil
}

// hostDetailRead gives a Linux host's numbers while its charts, which read
// the range, are still being read.
func (s *Service) hostDetailRead(ctx context.Context, w Workspace, r Range, node string) (*HostDetail, error) {
	one := nodeSelector(w, "node="+quote(node))
	sel := func(extra string) string { return nodeSelector(w, "node="+quote(node), extra) }
	cur := 5 * time.Minute
	win := r.Window
	b := s.newBatch(ctx, r)
	b.instant("owned", fmt.Sprintf(`%s and on (cluster, node) group by (cluster, node) (node_boot_time_seconds%s or artemis_pod_tags%s or windows_system_system_up_time%s)`, hostScope(w), one, one, one))
	b.instant("windows", fmt.Sprintf(`max(windows_os_info%s)`, one))
	b.instant("modes", fmt.Sprintf(`100 * avg by (mode) (%s)`, rateExpr("node_cpu_seconds_total", one, cur)))
	b.instant("cores", fmt.Sprintf(`count(count by (cpu) (node_cpu_seconds_total%s))`, one))
	b.instant("pressure", fmt.Sprintf(`100 * max(%s)`, rateExpr("node_pressure_cpu_waiting_seconds_total", one, cur)))
	b.instant("mem_pressure", fmt.Sprintf(`100 * max(%s)`, rateExpr("node_pressure_memory_waiting_seconds_total", one, cur)))
	b.instant("io_pressure", fmt.Sprintf(`100 * max(%s)`, rateExpr("node_pressure_io_waiting_seconds_total", one, cur)))
	b.instant("conntrack", fmt.Sprintf(`100 * max(node_nf_conntrack_entries%s) / max(node_nf_conntrack_entries_limit%s)`, one, one))
	for _, n := range []string{"node_load1", "node_load5", "node_load15", "node_memory_MemTotal_bytes", "node_memory_MemAvailable_bytes", "node_memory_Cached_bytes",
		"node_memory_Buffers_bytes", "node_memory_SwapTotal_bytes", "node_memory_SwapFree_bytes", "node_netstat_Tcp_CurrEstab", "node_filefd_allocated", "node_filefd_maximum"} {
		b.instant(n, fmt.Sprintf(`max(%s%s)`, n, one))
	}
	b.instant("oom", fmt.Sprintf(`max(increase(node_vmstat_oom_kill%s[%s]))`, one, promDuration(r.Duration)))
	b.instant("uptime", fmt.Sprintf(`time() - max(node_boot_time_seconds%s)`, one))
	b.instant("ctx", fmt.Sprintf(`max(%s)`, rateExpr("node_context_switches_total", one, cur)))
	b.instant("retrans", fmt.Sprintf(`100 * sum(%s) / sum(%s)`, rateExpr("node_netstat_Tcp_RetransSegs", one, cur), rateExpr("node_netstat_Tcp_OutSegs", one, cur)))
	b.instant("uname", fmt.Sprintf(`max by (release) (node_uname_info%s)`, one))
	b.instant("os", fmt.Sprintf(`max by (pretty_name) (node_os_info%s)`, one))
	fs := sel(hostFilesystems)
	fsBy := "mountpoint, device, fstype"
	b.instant("fs_size", fmt.Sprintf(`max by (%s) (node_filesystem_size_bytes%s)`, fsBy, fs))
	b.instant("fs_avail", fmt.Sprintf(`max by (%s) (node_filesystem_avail_bytes%s)`, fsBy, fs))
	b.instant("fs_inodes", fmt.Sprintf(`max by (%s) (100 * (1 - node_filesystem_files_free%s / node_filesystem_files%s))`, fsBy, fs, fs))
	b.instant("fs_ro", fmt.Sprintf(`max by (%s) (node_filesystem_readonly%s)`, fsBy, fs))
	b.instant("fs_full", fmt.Sprintf(`max by (%s) ((node_filesystem_avail_bytes%s / -deriv(node_filesystem_avail_bytes%s[6h])) > 0) / 86400`, fsBy, fs, fs))
	nic := sel(virtualInterfaces)
	for name, metric := range map[string]string{"rx": "node_network_receive_bytes_total", "tx": "node_network_transmit_bytes_total", "rx_err": "node_network_receive_errs_total",
		"tx_err": "node_network_transmit_errs_total", "rx_drop": "node_network_receive_drop_total", "tx_drop": "node_network_transmit_drop_total"} {
		b.instant(name, fmt.Sprintf(`sum by (device) (%s)`, rateExpr(metric, nic, cur)))
	}
	disk := sel(realDisks)
	b.instant("d_read", fmt.Sprintf(`sum by (device) (%s)`, rateExpr("node_disk_read_bytes_total", disk, cur)))
	b.instant("d_write", fmt.Sprintf(`sum by (device) (%s)`, rateExpr("node_disk_written_bytes_total", disk, cur)))
	b.instant("d_busy", fmt.Sprintf(`100 * sum by (device) (%s)`, rateExpr("node_disk_io_time_seconds_total", disk, cur)))

	charts := s.newBatch(ctx, r)
	draw := func() {
		charts.rangeQuery("s_modes", fmt.Sprintf(`100 * avg by (mode) (%s)`, rateExpr("node_cpu_seconds_total", sel(`mode=~"user|system|iowait|steal|irq|softirq|nice"`), win)))
		charts.rangeQuery("s_mem", fmt.Sprintf(`label_replace(max(node_memory_MemTotal_bytes%s - node_memory_MemAvailable_bytes%s), "kind", "used", "", "") or label_replace(max(node_memory_Cached_bytes%s), "kind", "cached", "", "") or label_replace(max(node_memory_Buffers_bytes%s), "kind", "buffers", "", "")`, one, one, one, one))
		charts.rangeQuery("s_net", fmt.Sprintf(`label_replace(sum(%s), "dir", "received", "", "") or label_replace(sum(%s), "dir", "sent", "", "")`, rateExpr("node_network_receive_bytes_total", nic, win), rateExpr("node_network_transmit_bytes_total", nic, win)))
		charts.rangeQuery("s_disk", fmt.Sprintf(`label_replace(sum(%s), "dir", "read", "", "") or label_replace(sum(%s), "dir", "written", "", "")`, rateExpr("node_disk_read_bytes_total", disk, win), rateExpr("node_disk_written_bytes_total", disk, win)))
		charts.rangeQuery("s_load", fmt.Sprintf(`label_replace(max(node_load1%s), "kind", "load 1m", "", "") or label_replace(count(node_cpu_seconds_total%s), "kind", "cores", "", "")`, one, sel(`mode="idle"`)))
		charts.rangeQuery("s_fs", fmt.Sprintf(`max by (mountpoint) (100 * (1 - node_filesystem_avail_bytes%s / node_filesystem_size_bytes%s))`, fs, fs))
	}
	// Few queries over more than longWindow run at once (limit.go): six charts
	// took every place, and the kills counted over the range waited for them.
	numbersFirst := r.Duration > longWindow
	if !numbersFirst {
		draw()
	}
	if err := b.wait(); err != nil {
		return nil, err
	}
	if len(b.samples["owned"]) == 0 {
		return nil, ErrNotFound
	}
	scalar := func(name string) *float64 {
		if len(b.samples[name]) == 0 {
			return nil
		}
		return number(b.samples[name][0].Value)
	}
	out := &HostDetail{Workspace: w, Node: node, Range: r.Key, GeneratedAt: b.at.UTC(), Filesystems: []HostFilesystem{}, Interfaces: []HostInterface{}, Disks: []HostDisk{},
		Platform: "linux", Containers: []HostContainer{}}
	if len(b.samples["windows"]) > 0 {
		if err := s.windowsHostDetail(ctx, w, r, node, out); err != nil {
			return nil, err
		}
		return out, nil
	}
	out.Containers = s.dockerContainers(ctx, w, r, node)
	for _, s := range b.samples["uname"] {
		out.Kernel = s.Labels["release"]
	}
	for _, s := range b.samples["os"] {
		out.OS = s.Labels["pretty_name"]
	}
	modes := byLabel(b.samples["modes"], "mode")
	if idle, ok := modes["idle"]; ok {
		out.CPUPct = number(math.Max(0, math.Min(100, 100-idle)))
	}
	out.IOWaitPct, out.StealPct = lookup(modes, "iowait"), lookup(modes, "steal")
	out.Cores, out.CPUPressurePct = scalar("cores"), scalar("pressure")
	out.MemoryPressurePct, out.IOPressurePct, out.ConntrackPct = scalar("mem_pressure"), scalar("io_pressure"), scalar("conntrack")
	out.Load1, out.Load5, out.Load15 = scalar("node_load1"), scalar("node_load5"), scalar("node_load15")
	out.MemoryTotal, out.MemoryCached, out.MemoryBuffers = scalar("node_memory_MemTotal_bytes"), scalar("node_memory_Cached_bytes"), scalar("node_memory_Buffers_bytes")
	if t, a := scalar("node_memory_MemTotal_bytes"), scalar("node_memory_MemAvailable_bytes"); t != nil && a != nil {
		out.MemoryUsed = number(*t - *a)
	}
	out.SwapTotal = scalar("node_memory_SwapTotal_bytes")
	if t, f := out.SwapTotal, scalar("node_memory_SwapFree_bytes"); t != nil && f != nil && *t > 0 {
		out.SwapUsed = number(*t - *f)
	}
	if oom := scalar("oom"); oom != nil {
		out.OOMKills = number(math.Round(*oom))
	}
	out.UptimeSec, out.TCPEstablished, out.RetransPct = scalar("uptime"), scalar("node_netstat_Tcp_CurrEstab"), scalar("retrans")
	out.FilesOpen, out.FilesMax, out.ContextSwitch = scalar("node_filefd_allocated"), scalar("node_filefd_maximum"), scalar("ctx")
	if out.FilesMax != nil && *out.FilesMax > 1e15 {
		out.FilesMax = nil // the kernel's "no limit"
	}

	fsKey := func(l map[string]string) string { return l["mountpoint"] }
	byFS := func(name string) map[string]float64 {
		m := map[string]float64{}
		for _, s := range b.samples[name] {
			m[fsKey(s.Labels)] = s.Value
		}
		return m
	}
	avail, inodes, ro, full := byFS("fs_avail"), byFS("fs_inodes"), byFS("fs_ro"), byFS("fs_full")
	for _, s := range b.samples["fs_size"] {
		mp := fsKey(s.Labels)
		f := HostFilesystem{Mountpoint: mp, Device: s.Labels["device"], FSType: s.Labels["fstype"], SizeBytes: number(s.Value), AvailBytes: lookup(avail, mp), InodesPct: lookup(inodes, mp), ReadOnly: ro[mp] == 1}
		if a, ok := avail[mp]; ok && s.Value > 0 {
			f.UsedPct = number(100 * (1 - a/s.Value))
		}
		if d, ok := full[mp]; ok && d < 365 {
			f.DaysToFull = number(d)
		}
		out.Filesystems = append(out.Filesystems, f)
	}
	sort.Slice(out.Filesystems, func(i, j int) bool { return out.Filesystems[i].Mountpoint < out.Filesystems[j].Mountpoint })

	dev := func(name string) map[string]float64 { return byLabel(b.samples[name], "device") }
	rx, tx, rxe, txe, rxd, txd := dev("rx"), dev("tx"), dev("rx_err"), dev("tx_err"), dev("rx_drop"), dev("tx_drop")
	for _, d := range sortedDevices(rx, tx) {
		out.Interfaces = append(out.Interfaces, HostInterface{Device: d, RxBps: lookup(rx, d), TxBps: lookup(tx, d), RxErrors: lookup(rxe, d), TxErrors: lookup(txe, d), RxDrops: lookup(rxd, d), TxDrops: lookup(txd, d)})
	}
	rd, wr, busy := dev("d_read"), dev("d_write"), dev("d_busy")
	for _, d := range sortedDevices(rd, wr, busy) {
		out.Disks = append(out.Disks, HostDisk{Device: d, ReadBps: lookup(rd, d), WriteBps: lookup(wr, d), BusyPct: lookup(busy, d)})
	}
	if numbersFirst {
		draw()
	}
	soFar := *out
	soFar.CPUModes, soFar.Memory, soFar.Network = []NamedSeries{}, []NamedSeries{}, []NamedSeries{}
	soFar.DiskIO, soFar.Load, soFar.DiskUsage = []NamedSeries{}, []NamedSeries{}, []NamedSeries{}
	soFar.Pending = []string{"charts"}
	publishPart(ctx, &soFar)
	if err := charts.wait(); err != nil {
		return nil, err
	}
	out.CPUModes = named(charts.series["s_modes"], "mode", 1)
	out.Memory = named(charts.series["s_mem"], "kind", 1)
	out.Network = named(charts.series["s_net"], "dir", 1)
	out.DiskIO = named(charts.series["s_disk"], "dir", 1)
	out.Load = named(charts.series["s_load"], "kind", 1)
	out.DiskUsage = named(charts.series["s_fs"], "mountpoint", 1)
	return out, nil
}

func sortedDevices(maps ...map[string]float64) []string {
	seen := map[string]bool{}
	out := []string{}
	for _, m := range maps {
		for d := range m {
			if d != "" && !seen[d] {
				seen[d] = true
				out = append(out, d)
			}
		}
	}
	sort.Strings(out)
	return out
}
