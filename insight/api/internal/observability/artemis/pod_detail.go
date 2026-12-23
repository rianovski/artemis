package artemis

import (
	"context"
	"fmt"
	"math"
	"regexp"
	"sort"
	"strings"
	"time"
)

// Observability phase 13.1: everything the hub knows about one pod, per
// container: state and why, restarts with the last exit and its reason,
// requests and limits beside what it uses, CPU throttling, the image it runs,
// its volumes and its Kubernetes events. The pod must belong to the
// workspace (artemis_pod_tags); every other query is pinned to that one pod.

// ContainerDetail is one container of a pod.
type ContainerDetail struct {
	Name             string     `json:"name"`
	Image            string     `json:"image"`
	ImageID          string     `json:"image_id"`
	Ready            bool       `json:"ready"`
	State            string     `json:"state"`
	Reason           string     `json:"reason"`
	StartedAt        *time.Time `json:"started_at"`
	Restarts         float64    `json:"restarts"`
	LastReason       string     `json:"last_reason"`
	LastExitCode     *float64   `json:"last_exit_code"`
	LastTerminatedAt *time.Time `json:"last_terminated_at"`
	CPURequest       *float64   `json:"cpu_request_cores"`
	CPULimit         *float64   `json:"cpu_limit_cores"`
	MemoryRequest    *float64   `json:"memory_request_bytes"`
	MemoryLimit      *float64   `json:"memory_limit_bytes"`
	CPU              *float64   `json:"cpu_cores"`
	CPUPeak          *float64   `json:"cpu_peak_cores"`
	Memory           *float64   `json:"memory_bytes"`
	MemoryPeak       *float64   `json:"memory_peak_bytes"`
	RSS              *float64   `json:"rss_bytes"`
	ThrottledPct     *float64   `json:"throttled_pct"`
	// OOMKills is memory kills inside the container in the range, counting a
	// child process killed while the container kept running; nil until the
	// agent sends the series.
	OOMKills *float64 `json:"oom_kills"`
}

// PodDNS is the pod's DNS use over the last 5 minutes; the whole field is nil
// until the agent sends DNS series for the pod.
type PodDNS struct {
	RequestsPS  *float64 `json:"requests_per_sec"`
	ErrorPct    *float64 `json:"error_pct"`
	NXDomainPct *float64 `json:"nxdomain_pct"`
	TimeoutsPS  *float64 `json:"timeouts_per_sec"`
	MeanMs      *float64 `json:"mean_latency_ms"`
}

// PodDetail is one pod, complete.
type PodDetail struct {
	Workspace      Workspace         `json:"workspace"`
	Range          string            `json:"range"`
	GeneratedAt    time.Time         `json:"generated_at"`
	Namespace      string            `json:"namespace"`
	Pod            string            `json:"pod"`
	Node           string            `json:"node"`
	Phase          string            `json:"phase"`
	Reason         string            `json:"reason"`
	QoS            string            `json:"qos"`
	Ready          bool              `json:"ready"`
	OwnerKind      string            `json:"owner_kind"`
	OwnerName      string            `json:"owner_name"`
	Workload       string            `json:"workload"`
	WorkloadKind   string            `json:"workload_kind"`
	ServiceAccount string            `json:"service_account"`
	CreatedAt      *time.Time        `json:"created_at"`
	StartedAt      *time.Time        `json:"started_at"`
	HostNetwork    bool              `json:"host_network"`
	Volumes        []string          `json:"volumes"`
	Containers     []ContainerDetail `json:"containers"`
	Events         []Event           `json:"events"`
	DNS            *PodDNS           `json:"dns"`
	CPU            []NamedSeries     `json:"cpu"`
	Memory         []NamedSeries     `json:"memory"`
	Throttled      []NamedSeries     `json:"throttled"`
	Network        []NamedSeries     `json:"network"`
	NetworkErrors  []NamedSeries     `json:"network_errors"`
	Restarts       []NamedSeries     `json:"restarts"`
}

// A ReplicaSet is named <deployment>-<pod-template-hash>.
var podTemplateHash = regexp.MustCompile(`^(.+)-[bcdfghjklmnpqrstvwxz2456789]{5,10}$`)

// podWorkload names what a person thinks of as the pod's workload.
func podWorkload(kind, name string) (string, string) {
	if kind == "ReplicaSet" {
		if m := podTemplateHash.FindStringSubmatch(name); m != nil {
			return m[1], "Deployment"
		}
	}
	if kind == "Job" {
		if m := regexp.MustCompile(`^(.+)-\d{8,}$`).FindStringSubmatch(name); m != nil {
			return m[1], "CronJob"
		}
	}
	return name, kind
}

// imageName drops the registry host from an image reference
// (registry.example/team/app:1.2@sha256:… → team/app:1.2): hosts are not shown.
func imageName(spec string) string {
	if at := strings.Index(spec, "@"); at >= 0 {
		spec = spec[:at]
	}
	if slash := strings.Index(spec, "/"); slash > 0 {
		first := spec[:slash]
		if strings.ContainsAny(first, ".:") || first == "localhost" {
			spec = spec[slash+1:]
		}
	}
	return spec
}

// imageDigest is the sha256 digest in an image id or reference, or "".
func imageDigest(id string) string {
	if at := strings.LastIndex(id, "sha256:"); at >= 0 && len(id) >= at+71 {
		return id[at : at+71]
	}
	return ""
}

func unix(v float64) *time.Time {
	if math.IsNaN(v) || v <= 0 {
		return nil
	}
	t := time.Unix(int64(v), 0).UTC()
	return &t
}

// PodDetailOf reads one pod of the workspace, complete.
func (s *Service) PodDetailOf(ctx context.Context, w Workspace, r Range, namespace, pod string) (*PodDetail, error) {
	if !ValidLabel(namespace) || !ValidLabel(pod) {
		return nil, ErrNotFound
	}
	key := fmt.Sprintf("pod-detail|%s|%s|%s/%s", w.Key(), r.Key, namespace, pod)
	if value, ok := s.cached(key); ok {
		return value.(*PodDetail), nil
	}
	c := quote(w.Cluster)
	one := fmt.Sprintf(`cluster=%s,namespace=%s,pod=%s`, c, quote(namespace), quote(pod))
	cad := fmt.Sprintf(`{%s,component="cadvisor",container!="",container!="POD"}`, one)
	win := promDuration(r.Window)
	span := promDuration(r.Duration)
	b := s.newBatch(ctx, r)
	b.instant("owned", inPods(w, fmt.Sprintf(`group by (cluster, namespace, pod, node) (artemis_pod_tags{%s})`, one)))
	b.instant("phase", fmt.Sprintf(`max by (phase) (kube_pod_status_phase{%s} == 1)`, one))
	b.instant("reason", fmt.Sprintf(`max by (reason) (kube_pod_status_reason{%s} == 1)`, one))
	b.instant("qos", fmt.Sprintf(`max by (qos_class) (kube_pod_status_qos_class{%s} == 1)`, one))
	b.instant("ready", fmt.Sprintf(`max by (condition) (kube_pod_status_ready{%s} == 1)`, one))
	b.instant("owner", fmt.Sprintf(`max by (owner_kind, owner_name) (kube_pod_owner{%s,owner_is_controller="true"})`, one))
	b.instant("sa", fmt.Sprintf(`max by (service_account) (kube_pod_service_account{%s})`, one))
	b.instant("created", fmt.Sprintf(`max(kube_pod_created{%s})`, one))
	b.instant("started", fmt.Sprintf(`max(kube_pod_start_time{%s})`, one))
	b.instant("pvc", fmt.Sprintf(`max by (persistentvolumeclaim) (kube_pod_spec_volumes_persistentvolumeclaims_info{%s})`, one))
	b.instant("info", fmt.Sprintf(`max by (container, image_spec, image_id) (kube_pod_container_info{%s})`, one))
	b.instant("c_ready", fmt.Sprintf(`max by (container) (kube_pod_container_status_ready{%s})`, one))
	b.instant("c_running", fmt.Sprintf(`max by (container) (kube_pod_container_status_running{%s})`, one))
	b.instant("c_waiting", fmt.Sprintf(`max by (container, reason) (kube_pod_container_status_waiting_reason{%s} == 1)`, one))
	b.instant("c_terminated", fmt.Sprintf(`max by (container, reason) (kube_pod_container_status_terminated_reason{%s} == 1)`, one))
	b.instant("c_started", fmt.Sprintf(`max by (container) (kube_pod_container_state_started{%s})`, one))
	b.instant("c_restarts", fmt.Sprintf(`max by (container) (kube_pod_container_status_restarts_total{%s})`, one))
	b.instant("c_last_reason", fmt.Sprintf(`max by (container, reason) (kube_pod_container_status_last_terminated_reason{%s} == 1)`, one))
	b.instant("c_last_exit", fmt.Sprintf(`max by (container) (kube_pod_container_status_last_terminated_exitcode{%s})`, one))
	b.instant("c_last_at", fmt.Sprintf(`max by (container) (kube_pod_container_status_last_terminated_timestamp{%s})`, one))
	b.instant("c_requests", fmt.Sprintf(`max by (container, resource) (kube_pod_container_resource_requests{%s})`, one))
	b.instant("c_limits", fmt.Sprintf(`max by (container, resource) (kube_pod_container_resource_limits{%s})`, one))
	b.instant("c_cpu", fmt.Sprintf(`sum by (container) (rate(container_cpu_usage_seconds_total%s[%s]))`, cad, win))
	b.instant("c_cpu_peak", fmt.Sprintf(`max_over_time(sum by (container) (rate(container_cpu_usage_seconds_total%s[%s]))[%s:%s])`, cad, win, span, win))
	b.instant("c_mem", fmt.Sprintf(`sum by (container) (container_memory_working_set_bytes%s)`, cad))
	b.instant("c_mem_peak", fmt.Sprintf(`sum by (container) (max_over_time(container_memory_working_set_bytes%s[%s]))`, cad, span))
	b.instant("c_rss", fmt.Sprintf(`sum by (container) (container_memory_rss%s)`, cad))
	b.instant("c_throttled", fmt.Sprintf(`100 * sum by (container) (increase(container_cpu_cfs_throttled_periods_total%s[%s])) / sum by (container) (increase(container_cpu_cfs_periods_total%s[%s])) > 0`, cad, span, cad, span))
	b.instant("c_oom", fmt.Sprintf(`sum by (container) (increase(container_oom_events_total{%s,container!="",container!="POD"}[%s]))`, one, span))
	// The capture labels the pod "namespace/pod".
	dns := fmt.Sprintf(`{cluster=%s,namespace=%s,pod=~%s}`, c, quote(namespace), quote(`(?:.*/)?`+regexp.QuoteMeta(pod)))
	b.instant("dns_requests", fmt.Sprintf(`sum by (rcode) (avg_over_time(unified_dns_requests_30s%s[5m]))`, dns))
	b.instant("dns_timeouts", fmt.Sprintf(`sum(avg_over_time(unified_dns_timeouts_30s%s[5m]))`, dns))
	b.instant("dns_latency", fmt.Sprintf(`avg(avg_over_time(unified_dns_latency_mean_seconds_30s%s[5m]))`, dns))
	b.instant("ifaces", fmt.Sprintf(`count by (interface) (container_network_receive_bytes_total{%s})`, one))
	b.rangeQuery("cpu", fmt.Sprintf(`sum by (container) (rate(container_cpu_usage_seconds_total%s[%s]))`, cad, win))
	b.rangeQuery("memory", fmt.Sprintf(`sum by (container) (container_memory_working_set_bytes%s)`, cad))
	b.rangeQuery("throttled", fmt.Sprintf(`100 * sum by (container) (rate(container_cpu_cfs_throttled_periods_total%s[%s])) / sum by (container) (rate(container_cpu_cfs_periods_total%s[%s]))`, cad, win, cad, win))
	b.rangeQuery("rx", fmt.Sprintf(`label_replace(sum(rate(container_network_receive_bytes_total{%s,interface="eth0"}[%s])), "dir", "received", "", "")`, one, win))
	b.rangeQuery("tx", fmt.Sprintf(`label_replace(sum(rate(container_network_transmit_bytes_total{%s,interface="eth0"}[%s])), "dir", "sent", "", "")`, one, win))
	b.rangeQuery("net_err", fmt.Sprintf(`label_replace(sum(rate(container_network_receive_errors_total{%s}[%s]) + rate(container_network_transmit_errors_total{%s}[%s])), "dir", "errors", "", "")`, one, win, one, win))
	b.rangeQuery("restarts", fmt.Sprintf(`sum by (container) (increase(kube_pod_container_status_restarts_total{%s}[%s]))`, one, win))
	for name, expr := range kubeEventQueries(w, r, b.days()) {
		if strings.HasPrefix(name, "k8s_pod") {
			b.instant(name, expr)
		}
	}
	if err := b.wait(); err != nil {
		return nil, err
	}
	if len(b.samples["owned"]) == 0 {
		return nil, ErrNotFound
	}
	label := func(name, l string) string {
		for _, sample := range b.samples[name] {
			return sample.Labels[l]
		}
		return ""
	}
	scalar := func(name string) float64 {
		for _, sample := range b.samples[name] {
			return sample.Value
		}
		return math.NaN()
	}
	out := &PodDetail{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), Namespace: namespace, Pod: pod,
		Node: b.samples["owned"][0].Labels["node"], Phase: label("phase", "phase"), Reason: label("reason", "reason"), QoS: label("qos", "qos_class"),
		Ready: label("ready", "condition") == "true", OwnerKind: label("owner", "owner_kind"), OwnerName: label("owner", "owner_name"),
		ServiceAccount: label("sa", "service_account"), CreatedAt: unix(scalar("created")), StartedAt: unix(scalar("started")),
		Volumes: []string{}, Containers: []ContainerDetail{}, Events: []Event{}}
	out.Workload, out.WorkloadKind = podWorkload(out.OwnerKind, out.OwnerName)
	if out.Workload == "" {
		out.Workload, out.WorkloadKind = pod, "Pod"
	}
	for _, sample := range b.samples["pvc"] {
		out.Volumes = append(out.Volumes, sample.Labels["persistentvolumeclaim"])
	}
	sort.Strings(out.Volumes)
	// A pod on the host network reports the node's interfaces, not its own.
	ifaces := map[string]bool{}
	for _, sample := range b.samples["ifaces"] {
		ifaces[sample.Labels["interface"]] = true
	}
	out.HostNetwork = len(ifaces) > 0 && !ifaces["eth0"]

	byName := map[string]*ContainerDetail{}
	get := func(name string) *ContainerDetail {
		if name == "" {
			return nil
		}
		if c, ok := byName[name]; ok {
			return c
		}
		c := &ContainerDetail{Name: name}
		byName[name] = c
		return c
	}
	for _, sample := range b.samples["info"] {
		if c := get(sample.Labels["container"]); c != nil {
			c.Image = imageName(sample.Labels["image_spec"])
			c.ImageID = imageDigest(sample.Labels["image_id"])
		}
	}
	each := func(name string, apply func(c *ContainerDetail, sample Sample)) {
		for _, sample := range b.samples[name] {
			if c := get(sample.Labels["container"]); c != nil {
				apply(c, sample)
			}
		}
	}
	each("c_ready", func(c *ContainerDetail, s Sample) { c.Ready = s.Value == 1 })
	each("c_running", func(c *ContainerDetail, s Sample) {
		if s.Value == 1 {
			c.State = "running"
		}
	})
	each("c_waiting", func(c *ContainerDetail, s Sample) { c.State, c.Reason = "waiting", s.Labels["reason"] })
	each("c_terminated", func(c *ContainerDetail, s Sample) { c.State, c.Reason = "terminated", s.Labels["reason"] })
	each("c_started", func(c *ContainerDetail, s Sample) { c.StartedAt = unix(s.Value) })
	each("c_restarts", func(c *ContainerDetail, s Sample) { c.Restarts = s.Value })
	each("c_last_reason", func(c *ContainerDetail, s Sample) { c.LastReason = s.Labels["reason"] })
	each("c_last_exit", func(c *ContainerDetail, s Sample) { c.LastExitCode = number(s.Value) })
	each("c_last_at", func(c *ContainerDetail, s Sample) { c.LastTerminatedAt = unix(s.Value) })
	each("c_requests", func(c *ContainerDetail, s Sample) {
		if s.Labels["resource"] == "cpu" {
			c.CPURequest = number(s.Value)
		} else if s.Labels["resource"] == "memory" {
			c.MemoryRequest = number(s.Value)
		}
	})
	each("c_limits", func(c *ContainerDetail, s Sample) {
		if s.Labels["resource"] == "cpu" {
			c.CPULimit = number(s.Value)
		} else if s.Labels["resource"] == "memory" {
			c.MemoryLimit = number(s.Value)
		}
	})
	each("c_cpu", func(c *ContainerDetail, s Sample) { c.CPU = number(s.Value) })
	each("c_cpu_peak", func(c *ContainerDetail, s Sample) { c.CPUPeak = number(s.Value) })
	each("c_mem", func(c *ContainerDetail, s Sample) { c.Memory = number(s.Value) })
	each("c_mem_peak", func(c *ContainerDetail, s Sample) { c.MemoryPeak = number(s.Value) })
	each("c_rss", func(c *ContainerDetail, s Sample) { c.RSS = number(s.Value) })
	each("c_throttled", func(c *ContainerDetail, s Sample) { c.ThrottledPct = number(s.Value) })
	each("c_oom", func(c *ContainerDetail, s Sample) { c.OOMKills = number(s.Value) })
	if len(b.samples["dns_requests"]) > 0 || len(b.samples["dns_timeouts"]) > 0 {
		dns := &PodDNS{}
		if len(b.samples["dns_requests"]) > 0 {
			byCode := map[string]float64{}
			for _, sample := range b.samples["dns_requests"] {
				byCode[strings.ToUpper(sample.Labels["rcode"])] += sample.Value / pixieWindow
			}
			rps, errPct, nxPct := dnsSummary(byCode)
			dns.RequestsPS, dns.ErrorPct, dns.NXDomainPct = number(rps), errPct, nxPct
		}
		if v := scalar("dns_timeouts"); !math.IsNaN(v) {
			dns.TimeoutsPS = number(v / pixieWindow)
		}
		if v := scalar("dns_latency"); !math.IsNaN(v) {
			dns.MeanMs = number(v * 1000)
		}
		out.DNS = dns
	}
	for _, c := range byName {
		if c.State == "" {
			c.State = "unknown"
		}
		out.Containers = append(out.Containers, *c)
	}
	sort.Slice(out.Containers, func(i, j int) bool { return out.Containers[i].Name < out.Containers[j].Name })

	start := float64(b.at.Add(-r.Duration).Unix())
	for _, e := range kubeEvents(b.samples, start) {
		if e.Pod == pod && e.Namespace == namespace {
			out.Events = append(out.Events, e)
		}
	}
	sort.Slice(out.Events, func(i, j int) bool { return out.Events[i].Time.After(out.Events[j].Time) })

	out.CPU = named(b.series["cpu"], "container", 1)
	out.Memory = named(b.series["memory"], "container", 1)
	out.Throttled = named(b.series["throttled"], "container", 1)
	out.Network = append(named(b.series["rx"], "dir", 1), named(b.series["tx"], "dir", 1)...)
	out.NetworkErrors = named(b.series["net_err"], "dir", 1)
	out.Restarts = named(b.series["restarts"], "container", 1)
	s.remember(key, out)
	return out, nil
}
