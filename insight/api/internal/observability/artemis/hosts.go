package artemis

import (
	"context"
	"fmt"
	"sort"
	"strings"
	"time"
)

// Phase 4: Infrastructure › Hosts. A workspace's hosts are the nodes its pods
// run on, plus machines whose agent labels their own metrics with the
// workspace (a VM reports cluster and project itself; a Windows Server
// reports windows_exporter's names, phase 18).

func hostScope(w Workspace) string { return hostScopeAt(w, "") }

// hostScopeAt is hostScope read once, at " @ end()", for a chart: worked out
// at each point it reads every pod of the range, 6 s over a month for the 17
// nodes they ran on (2026-12-23).
func hostScopeAt(w Workspace, at string) string {
	c, p := quote(w.Cluster), quote(w.Project)
	return fmt.Sprintf("(group by (cluster, node) (artemis_pod_tags{cluster=%s,project=%s}"+at+") or group by (cluster, node) (node_boot_time_seconds{cluster=%s,project=%s})"+
		" or group by (cluster, node) (windows_system_system_up_time{cluster=%s,project=%s}))", c, p, c, p, c, p)
}

func onHosts(w Workspace, expr string) string {
	return fmt.Sprintf("(%s) * on (cluster, node) group_left() %s", expr, hostScope(w))
}

// nodeSelector selects the workspace cluster's node metrics; hostScope then
// keeps only the workspace's hosts.
func nodeSelector(w Workspace, extra ...string) string {
	return "{" + strings.Join(append([]string{"cluster=" + quote(w.Cluster)}, extra...), ",") + "}"
}

// Interfaces that carry pod and bridge traffic, left out of host network totals.
const virtualInterfaces = `device!~"lo|veth.*|cni.*|flannel.*|cali.*|docker.*|br-.*|vxlan.*|tunl.*|kube-ipvs.*|lxc.*|cilium.*|eni.*|pod-id-link.*|nodelocaldns.*"`

// Filesystems that are not a host's own disks.
const hostFilesystems = `fstype!~"tmpfs|overlay|squashfs|nsfs|ramfs|devtmpfs|fuse.*",mountpoint!~"/var/lib/kubelet.*|/run.*|/boot.*|/snap.*|/var/lib/docker.*|/var/lib/containerd.*"`

// HostRow is one host of the workspace.
type HostRow struct {
	Node        string   `json:"node"`
	Cores       *float64 `json:"cores"`
	CPUPct      *float64 `json:"cpu_pct"`
	MemoryPct   *float64 `json:"memory_pct"`
	MemoryTotal *float64 `json:"memory_total_bytes"`
	DiskPct     *float64 `json:"disk_pct"`
	// DiskFullDays is when the first filesystem fills at its rate of the
	// last 6 hours; nil when none is filling.
	DiskFullDays *float64 `json:"disk_full_days"`
	Load1        *float64 `json:"load1"`
	NetRxBps     *float64 `json:"net_rx_bytes_per_sec"`
	NetTxBps     *float64 `json:"net_tx_bytes_per_sec"`
	RetransPct   *float64 `json:"tcp_retrans_pct"`
	// Share of the last 5 minutes some task waited for memory or I/O
	// (pressure stall information), the conntrack table's fill and the
	// busiest block device.
	MemoryPressurePct *float64 `json:"memory_pressure_pct"`
	IOPressurePct     *float64 `json:"io_pressure_pct"`
	ConntrackPct      *float64 `json:"conntrack_pct"`
	DiskBusyPct       *float64 `json:"disk_busy_pct"`
	UptimeSec         *float64 `json:"uptime_seconds"`
	Pods              int      `json:"pods"`
	Kernel            string   `json:"kernel"`
	// Platform is "linux" or "windows" (phase 18); Kernel then holds the
	// Windows product and build.
	Platform string `json:"platform"`
}

// Hosts is the hosts page.
type Hosts struct {
	Workspace   Workspace     `json:"workspace"`
	Range       string        `json:"range"`
	GeneratedAt time.Time     `json:"generated_at"`
	Hosts       []HostRow     `json:"hosts"`
	CPU         []NamedSeries `json:"cpu"`
	Memory      []NamedSeries `json:"memory"`
}

// Hosts serves the last answer at once while a newer one is read, and keeps a
// visited range warm, as the service list does.
func (s *Service) Hosts(ctx context.Context, w Workspace, r Range) (*Hosts, error) {
	key := "hosts|" + w.Key() + "|" + r.Key
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.hostsRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*Hosts), nil
}

func (s *Service) hostsRead(ctx context.Context, w Workspace, r Range) (*Hosts, error) {
	current := 5 * time.Minute
	by := "cluster, node"
	cpu := func(window time.Duration) string {
		// Clamped: while an agent pod is replaced, the old and new exporter write
		// the same series for a moment, rate() reads the interleaved samples as
		// counter resets and idle comes out far above 1 (CPU at -600%).
		// Windows Servers (phase 18) report windows_exporter's names; each query
		// takes them after "or".
		return onHosts(w, fmt.Sprintf("clamp(100 * (1 - avg by (%s) (%s)), 0, 100) or clamp(100 * (1 - avg by (%s) (%s)), 0, 100)",
			by, rateExpr("node_cpu_seconds_total", nodeSelector(w, `mode="idle"`), window),
			by, rateExpr("windows_cpu_time_total", nodeSelector(w, `mode="idle"`), window)))
	}
	memory := onHosts(w, fmt.Sprintf("100 * (1 - sum by (%s) (node_memory_MemAvailable_bytes%s) / sum by (%s) (node_memory_MemTotal_bytes%s))"+
		" or 100 * (1 - sum by (%s) (windows_memory_available_bytes%s) / sum by (%s) (windows_cs_physical_memory_bytes%s))",
		by, nodeSelector(w), by, nodeSelector(w), by, nodeSelector(w), by, nodeSelector(w)))
	fsSel := nodeSelector(w, hostFilesystems)
	winDisk := nodeSelector(w, `volume!~"HarddiskVolume.*"`)
	winNIC := nodeSelector(w, `nic!~".*(Loopback|isatap|Teredo|vEthernet).*"`)
	b := s.newBatch(ctx, r)
	b.instant("cpu", cpu(current))
	b.instant("cores", onHosts(w, fmt.Sprintf("count by (%s) (node_cpu_seconds_total%s) or max by (%s) (windows_cs_logical_processors%s)", by, nodeSelector(w, `mode="idle"`), by, nodeSelector(w))))
	b.instant("mem", memory)
	b.instant("mem_total", onHosts(w, fmt.Sprintf("sum by (%s) (node_memory_MemTotal_bytes%s) or sum by (%s) (windows_cs_physical_memory_bytes%s)", by, nodeSelector(w), by, nodeSelector(w))))
	b.instant("disk", onHosts(w, fmt.Sprintf("max by (%s) (100 * (1 - node_filesystem_avail_bytes%s / node_filesystem_size_bytes%s))"+
		" or max by (%s) (100 * (1 - windows_logical_disk_free_bytes%s / windows_logical_disk_size_bytes%s))", by, fsSel, fsSel, by, winDisk, winDisk)))
	b.instant("disk_full", onHosts(w, fmt.Sprintf("min by (%s) ((node_filesystem_avail_bytes%s / -deriv(node_filesystem_avail_bytes%s[6h])) > 0) / 86400"+
		" or min by (%s) ((windows_logical_disk_free_bytes%s / -deriv(windows_logical_disk_free_bytes%s[6h])) > 0) / 86400", by, fsSel, fsSel, by, winDisk, winDisk)))
	b.instant("load", onHosts(w, fmt.Sprintf("max by (%s) (node_load1%s)", by, nodeSelector(w))))
	b.instant("rx", onHosts(w, fmt.Sprintf("sum by (%s) (%s) or sum by (%s) (%s)", by, rateExpr("node_network_receive_bytes_total", nodeSelector(w, virtualInterfaces), current),
		by, rateExpr("windows_net_bytes_received_total", winNIC, current))))
	b.instant("tx", onHosts(w, fmt.Sprintf("sum by (%s) (%s) or sum by (%s) (%s)", by, rateExpr("node_network_transmit_bytes_total", nodeSelector(w, virtualInterfaces), current),
		by, rateExpr("windows_net_bytes_sent_total", winNIC, current))))
	b.instant("retrans", onHosts(w, fmt.Sprintf("100 * sum by (%s) (%s) / sum by (%s) (%s)", by,
		rateExpr("node_netstat_Tcp_RetransSegs", nodeSelector(w), current), by, rateExpr("node_netstat_Tcp_OutSegs", nodeSelector(w), current))))
	b.instant("mem_psi", onHosts(w, fmt.Sprintf("100 * max by (%s) (%s)", by, rateExpr("node_pressure_memory_waiting_seconds_total", nodeSelector(w), current))))
	b.instant("io_psi", onHosts(w, fmt.Sprintf("100 * max by (%s) (%s)", by, rateExpr("node_pressure_io_waiting_seconds_total", nodeSelector(w), current))))
	b.instant("conntrack", onHosts(w, fmt.Sprintf("100 * max by (%s) (node_nf_conntrack_entries%s) / max by (%s) (node_nf_conntrack_entries_limit%s)", by, nodeSelector(w), by, nodeSelector(w))))
	b.instant("disk_busy", onHosts(w, fmt.Sprintf("100 * max by (%s) (%s)", by, rateExpr("node_disk_io_time_seconds_total", nodeSelector(w, realDisks), current))))
	b.instant("uptime", onHosts(w, fmt.Sprintf("time() - max by (%s) (node_boot_time_seconds%s or windows_system_system_up_time%s)", by, nodeSelector(w), nodeSelector(w))))
	b.instant("pods", fmt.Sprintf("count by (%s) (group by (cluster, node, pod) (artemis_pod_tags{cluster=%s,project=%s}))", by, quote(w.Cluster), quote(w.Project)))
	b.instant("uname", onHosts(w, fmt.Sprintf("max by (cluster, node, release) (node_uname_info%s)", nodeSelector(w))))
	b.instant("windows", onHosts(w, fmt.Sprintf("max by (cluster, node, product, build_number) (windows_os_info%s)", nodeSelector(w))))
	b.instant("hosts", hostScope(w))
	// The hosts of the table: one that has left the workspace is in neither.
	charted := func(expr string) string { return strings.ReplaceAll(expr, hostScope(w), hostScopeAt(w, " @ end()")) }
	b.rangeQuery("cpu", charted(cpu(r.Window)))
	b.rangeQuery("mem", charted(memory))
	if err := b.wait(); err != nil {
		return nil, err
	}
	b.series["cpu"], b.series["mem"] = topSeries(b.series["cpu"], chartPods), topSeries(b.series["mem"], chartPods)
	val := func(name string) map[string]float64 { return byLabel(b.samples[name], "node") }
	cpuNow, cores, mem, memTotal, disk, load := val("cpu"), val("cores"), val("mem"), val("mem_total"), val("disk"), val("load")
	rx, tx, retrans, uptime, pods := val("rx"), val("tx"), val("retrans"), val("uptime"), val("pods")
	memPSI, ioPSI, conntrack, diskBusy := val("mem_psi"), val("io_psi"), val("conntrack"), val("disk_busy")
	diskFull := map[string]float64{}
	for node, days := range val("disk_full") {
		// Further out than a year is not a forecast worth showing.
		if days < 365 {
			diskFull[node] = days
		}
	}
	kernels := map[string]string{}
	for _, sample := range b.samples["uname"] {
		kernels[sample.Labels["node"]] = sample.Labels["release"]
	}
	windows := map[string]string{}
	for _, sample := range b.samples["windows"] {
		windows[sample.Labels["node"]] = strings.TrimSpace(sample.Labels["product"] + " " + sample.Labels["build_number"])
	}
	out := &Hosts{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), Hosts: []HostRow{}}
	seen := map[string]bool{}
	for _, sample := range b.samples["hosts"] {
		node := sample.Labels["node"]
		if node == "" || seen[node] {
			continue
		}
		seen[node] = true
		out.Hosts = append(out.Hosts, HostRow{Node: node, Cores: lookup(cores, node), CPUPct: lookup(cpuNow, node), MemoryPct: lookup(mem, node),
			MemoryTotal: lookup(memTotal, node), DiskPct: lookup(disk, node), DiskFullDays: lookup(diskFull, node), Load1: lookup(load, node), NetRxBps: lookup(rx, node),
			NetTxBps: lookup(tx, node), RetransPct: lookup(retrans, node), UptimeSec: lookup(uptime, node), Pods: int(pods[node]), Kernel: kernels[node],
			MemoryPressurePct: lookup(memPSI, node), IOPressurePct: lookup(ioPSI, node), ConntrackPct: lookup(conntrack, node), DiskBusyPct: lookup(diskBusy, node),
			Platform: "linux"})
		if os, ok := windows[node]; ok {
			row := &out.Hosts[len(out.Hosts)-1]
			row.Platform, row.Kernel = "windows", os
		}
	}
	sort.Slice(out.Hosts, func(i, j int) bool { return out.Hosts[i].Node < out.Hosts[j].Node })
	out.CPU = named(b.series["cpu"], "node", 1)
	out.Memory = named(b.series["mem"], "node", 1)
	return out, nil
}
