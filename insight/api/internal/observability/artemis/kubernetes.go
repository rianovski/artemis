package artemis

import (
	"context"
	"fmt"
	"math"
	"sort"
	"strings"
	"time"
)

// Phase 6: Kubernetes explorer beyond pods and Deployments — nodes,
// StatefulSets, DaemonSets, Jobs, CronJobs, PVCs, containers that are failing
// and request/usage rightsizing. Namespaced objects are joined to the
// workspace's namespaces; nodes are the ones its pods run on.

// NodeRow is one node the workspace runs on.
type NodeRow struct {
	Node          string   `json:"node"`
	Ready         bool     `json:"ready"`
	Pressure      []string `json:"pressure"`
	Unschedulable bool     `json:"unschedulable"`
	Roles         []string `json:"roles"`
	Kubelet       string   `json:"kubelet"`
	OS            string   `json:"os"`
	CPUAlloc      *float64 `json:"cpu_allocatable"`
	MemoryAlloc   *float64 `json:"memory_allocatable_bytes"`
	// Requested by the workspace's pods on this node.
	CPURequested    *float64 `json:"cpu_requested"`
	MemoryRequested *float64 `json:"memory_requested_bytes"`
	Pods            int      `json:"pods"`
}

// ControllerRow is a StatefulSet or DaemonSet.
type ControllerRow struct {
	Kind      string `json:"kind"`
	Namespace string `json:"namespace"`
	Name      string `json:"name"`
	Desired   int    `json:"desired"`
	Ready     int    `json:"ready"`
}

// JobRow is a Job.
type JobRow struct {
	Namespace string     `json:"namespace"`
	Name      string     `json:"name"`
	Owner     string     `json:"owner"`
	Active    int        `json:"active"`
	Succeeded int        `json:"succeeded"`
	Failed    int        `json:"failed"`
	Started   *time.Time `json:"started"`
	Completed *time.Time `json:"completed"`
}

// CronJobRow is a CronJob.
type CronJobRow struct {
	Namespace      string     `json:"namespace"`
	Name           string     `json:"name"`
	Schedule       string     `json:"schedule"`
	Suspended      bool       `json:"suspended"`
	Active         int        `json:"active"`
	LastSchedule   *time.Time `json:"last_schedule"`
	LastSuccessful *time.Time `json:"last_successful"`
	NextSchedule   *time.Time `json:"next_schedule"`
}

// PVCRow is a PersistentVolumeClaim.
type PVCRow struct {
	Namespace    string   `json:"namespace"`
	Name         string   `json:"name"`
	StorageClass string   `json:"storage_class"`
	Phase        string   `json:"phase"`
	Requested    *float64 `json:"requested_bytes"`
	// From the kubelet of the node the claim is mounted on; absent while no
	// pod mounts it or the node's agent does not read volumes.
	Used     *float64 `json:"used_bytes"`
	Capacity *float64 `json:"capacity_bytes"`
	// FullDays is when it is full at its growth of the last 6 hours; absent
	// while it does not grow or has under 3 hours of history.
	FullDays *float64 `json:"full_days,omitempty"`
}

// ContainerIssue is a container waiting or last terminated for a reason worth
// reading (CrashLoopBackOff, ImagePullBackOff, OOMKilled, Error).
type ContainerIssue struct {
	Namespace string     `json:"namespace"`
	Pod       string     `json:"pod"`
	Container string     `json:"container"`
	State     string     `json:"state"` // waiting, terminated
	Init      bool       `json:"init,omitempty"`
	Reason    string     `json:"reason"`
	At        *time.Time `json:"at"`
	ExitCode  *float64   `json:"exit_code"`
}

// ContainerOOM is a container whose cgroup killed a process for memory inside
// the range. It also counts a child process killed while the container keeps
// running, which a termination reason never shows.
type ContainerOOM struct {
	Namespace string  `json:"namespace"`
	Pod       string  `json:"pod"`
	Container string  `json:"container"`
	Kills     float64 `json:"kills"`
}

// PDBRow is a PodDisruptionBudget.
type PDBRow struct {
	Namespace          string `json:"namespace"`
	Name               string `json:"name"`
	Expected           int    `json:"expected"`
	CurrentHealthy     int    `json:"current_healthy"`
	DesiredHealthy     int    `json:"desired_healthy"`
	DisruptionsAllowed int    `json:"disruptions_allowed"`
}

// Blocking is a budget that allows no pod to be evicted: a node drain or a
// rolling upgrade stops on it.
func (p PDBRow) Blocking() bool { return p.DisruptionsAllowed == 0 && p.Expected > 0 }

// HPARow is a HorizontalPodAutoscaler. The condition fields are nil when the
// cluster reports the condition as unknown or not at all.
type HPARow struct {
	Namespace      string `json:"namespace"`
	Name           string `json:"name"`
	TargetKind     string `json:"target_kind"`
	TargetName     string `json:"target_name"`
	Min            int    `json:"min"`
	Max            int    `json:"max"`
	Current        int    `json:"current"`
	Desired        int    `json:"desired"`
	AbleToScale    *bool  `json:"able_to_scale"`
	ScalingActive  *bool  `json:"scaling_active"`
	ScalingLimited *bool  `json:"scaling_limited"`
}

// AtMaximum is an autoscaler that already runs as many pods as it may: more
// traffic cannot get more pods. A fixed size (min = max) is not one.
func (h HPARow) AtMaximum() bool { return h.Max > h.Min && h.Current >= h.Max }

// MetricsUnavailable is an autoscaler whose scaling is not active, which
// usually means it cannot read the metric it scales on.
// A target scaled to zero also turns scaling off (ScalingDisabled), which is intended.
func (h HPARow) MetricsUnavailable() bool {
	return h.ScalingActive != nil && !*h.ScalingActive && h.Current > 0
}

// CannotScale is an autoscaler that reports it is unable to change replicas.
func (h HPARow) CannotScale() bool { return h.AbleToScale != nil && !*h.AbleToScale }

// NeedsAttention is any of the three.
func (h HPARow) NeedsAttention() bool {
	return h.AtMaximum() || h.MetricsUnavailable() || h.CannotScale()
}

// RightsizeRow compares a container's requests and limits with what it used
// over the range.
type RightsizeRow struct {
	Namespace     string   `json:"namespace"`
	Pod           string   `json:"pod"`
	Container     string   `json:"container"`
	CPURequest    *float64 `json:"cpu_request"`
	CPULimit      *float64 `json:"cpu_limit"`
	CPUAvg        *float64 `json:"cpu_avg"`
	CPUPeak       *float64 `json:"cpu_peak"`
	MemoryRequest *float64 `json:"memory_request_bytes"`
	MemoryLimit   *float64 `json:"memory_limit_bytes"`
	MemoryPeak    *float64 `json:"memory_peak_bytes"`
	// Advice: "over" (peak well under the request), "under" (peak over the
	// request or near the limit), "missing" (no request or limit set), "".
	CPUAdvice    string `json:"cpu_advice"`
	MemoryAdvice string `json:"memory_advice"`
}

// Kubernetes is the Kubernetes explorer page.
type Kubernetes struct {
	Workspace   Workspace        `json:"workspace"`
	Range       string           `json:"range"`
	GeneratedAt time.Time        `json:"generated_at"`
	Nodes       []NodeRow        `json:"nodes"`
	Controllers []ControllerRow  `json:"controllers"`
	Jobs        []JobRow         `json:"jobs"`
	CronJobs    []CronJobRow     `json:"cronjobs"`
	PVCs        []PVCRow         `json:"pvcs"`
	PDBs        []PDBRow         `json:"pdbs"`
	HPAs        []HPARow         `json:"hpas"`
	Issues      []ContainerIssue `json:"issues"`
	// OOMEvents is empty until the agent sends container_oom_events_total.
	OOMEvents    []ContainerOOM `json:"oom_events"`
	Rightsizing  []RightsizeRow `json:"rightsizing"`
	OOMKilled    int            `json:"oom_killed"`
	CrashLooping int            `json:"crash_looping"`
}

func unixTime(v float64) *time.Time {
	if v <= 0 || math.IsNaN(v) {
		return nil
	}
	t := time.Unix(int64(v), 0).UTC()
	return &t
}

func objKey(l map[string]string, name string) string { return l["namespace"] + "/" + l[name] }

func containerKey(l map[string]string) string {
	return l["namespace"] + "/" + l["pod"] + "/" + l["container"]
}

// Kubernetes serves the last answer at once while a newer one is read, and keeps
// a visited range warm.
func (s *Service) Kubernetes(ctx context.Context, w Workspace, r Range) (*Kubernetes, error) {
	key := "kubernetes|" + w.Key() + "|" + r.Key
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.kubernetesRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*Kubernetes), nil
}

func (s *Service) kubernetesRead(ctx context.Context, w Workspace, r Range) (*Kubernetes, error) {
	c := quote(w.Cluster)
	ns := func(expr string) string { return inNamespaces(w, expr) }
	window := promDuration(r.Duration)
	b := s.newBatch(ctx, r)
	// Nodes
	onNodes := func(expr string) string { return onHosts(w, expr) }
	b.instant("node_info", onNodes(fmt.Sprintf("max by (cluster, node, kubelet_version, os_image) (kube_node_info{cluster=%s})", c)))
	b.instant("node_cond", onNodes(fmt.Sprintf(`max by (cluster, node, condition) (kube_node_status_condition{cluster=%s,status="true"} == 1)`, c)))
	b.instant("node_role", onNodes(fmt.Sprintf("max by (cluster, node, role) (kube_node_role{cluster=%s})", c)))
	b.instant("node_unsched", onNodes(fmt.Sprintf("max by (cluster, node) (kube_node_spec_unschedulable{cluster=%s} == 1)", c)))
	b.instant("node_cpu", onNodes(fmt.Sprintf(`max by (cluster, node) (kube_node_status_allocatable{cluster=%s,resource="cpu"})`, c)))
	b.instant("node_mem", onNodes(fmt.Sprintf(`max by (cluster, node) (kube_node_status_allocatable{cluster=%s,resource="memory"})`, c)))
	podsOnNode := fmt.Sprintf("group by (cluster, namespace, pod, node) (artemis_pod_tags{cluster=%s,project=%s})", c, quote(w.Project))
	b.instant("node_req_cpu", fmt.Sprintf(`sum by (cluster, node) (sum by (cluster, namespace, pod) (kube_pod_container_resource_requests{cluster=%s,resource="cpu"}) * on (cluster, namespace, pod) group_left(node) %s)`, c, podsOnNode))
	b.instant("node_req_mem", fmt.Sprintf(`sum by (cluster, node) (sum by (cluster, namespace, pod) (kube_pod_container_resource_requests{cluster=%s,resource="memory"}) * on (cluster, namespace, pod) group_left(node) %s)`, c, podsOnNode))
	b.instant("node_pods", fmt.Sprintf("count by (cluster, node) (%s)", podsOnNode))
	// Controllers
	b.instant("sts_desired", ns(fmt.Sprintf("max by (cluster, namespace, statefulset) (kube_statefulset_replicas{cluster=%s})", c)))
	b.instant("sts_ready", ns(fmt.Sprintf("max by (cluster, namespace, statefulset) (kube_statefulset_status_replicas_ready{cluster=%s})", c)))
	b.instant("ds_desired", ns(fmt.Sprintf("max by (cluster, namespace, daemonset) (kube_daemonset_status_desired_number_scheduled{cluster=%s})", c)))
	b.instant("ds_ready", ns(fmt.Sprintf("max by (cluster, namespace, daemonset) (kube_daemonset_status_number_ready{cluster=%s})", c)))
	// Jobs and CronJobs
	b.instant("job_owner", ns(fmt.Sprintf("max by (cluster, namespace, job_name, owner_name) (kube_job_owner{cluster=%s})", c)))
	for _, m := range []string{"active", "succeeded", "failed", "start_time", "completion_time"} {
		b.instant("job_"+m, ns(fmt.Sprintf("max by (cluster, namespace, job_name) (kube_job_status_%s{cluster=%s})", m, c)))
	}
	b.instant("cron_info", ns(fmt.Sprintf("max by (cluster, namespace, cronjob, schedule) (kube_cronjob_info{cluster=%s})", c)))
	for _, m := range []string{"spec_suspend", "status_active", "status_last_schedule_time", "status_last_successful_time", "next_schedule_time"} {
		b.instant("cron_"+m, ns(fmt.Sprintf("max by (cluster, namespace, cronjob) (kube_cronjob_%s{cluster=%s})", m, c)))
	}
	// PVCs
	b.instant("pvc_info", ns(fmt.Sprintf("max by (cluster, namespace, persistentvolumeclaim, storageclass) (kube_persistentvolumeclaim_info{cluster=%s})", c)))
	b.instant("pvc_phase", ns(fmt.Sprintf("max by (cluster, namespace, persistentvolumeclaim, phase) (kube_persistentvolumeclaim_status_phase{cluster=%s} == 1)", c)))
	b.instant("pvc_size", ns(fmt.Sprintf("max by (cluster, namespace, persistentvolumeclaim) (kube_persistentvolumeclaim_resource_requests_storage_bytes{cluster=%s})", c)))
	b.instant("pvc_used", ns(fmt.Sprintf("max by (cluster, namespace, persistentvolumeclaim) (kubelet_volume_stats_used_bytes{cluster=%s})", c)))
	b.instant("pvc_full_days", ns(volumeFullDays(w)))
	b.instant("pvc_capacity", ns(fmt.Sprintf("max by (cluster, namespace, persistentvolumeclaim) (kubelet_volume_stats_capacity_bytes{cluster=%s})", c)))
	// PodDisruptionBudgets
	for name, metric := range map[string]string{"pdb_allowed": "pod_disruptions_allowed", "pdb_expected": "expected_pods", "pdb_healthy": "current_healthy", "pdb_desired": "desired_healthy"} {
		b.instant(name, ns(fmt.Sprintf("max by (cluster, namespace, poddisruptionbudget) (kube_poddisruptionbudget_status_%s{cluster=%s})", metric, c)))
	}
	// HorizontalPodAutoscalers
	b.instant("hpa_info", ns(fmt.Sprintf("max by (cluster, namespace, horizontalpodautoscaler, scaletargetref_kind, scaletargetref_name) (kube_horizontalpodautoscaler_info{cluster=%s})", c)))
	for name, metric := range map[string]string{"hpa_min": "spec_min_replicas", "hpa_max": "spec_max_replicas", "hpa_current": "status_current_replicas", "hpa_desired": "status_desired_replicas"} {
		b.instant(name, ns(fmt.Sprintf("max by (cluster, namespace, horizontalpodautoscaler) (kube_horizontalpodautoscaler_%s{cluster=%s})", metric, c)))
	}
	b.instant("hpa_condition", ns(fmt.Sprintf("max by (cluster, namespace, horizontalpodautoscaler, condition, status) (kube_horizontalpodautoscaler_status_condition{cluster=%s} == 1)", c)))
	// Containers in trouble
	b.instant("waiting", inPods(w, fmt.Sprintf(`max by (cluster, namespace, pod, container, reason) (kube_pod_container_status_waiting_reason{cluster=%s,reason!="ContainerCreating"} == 1)`, c)))
	b.instant("init_waiting", inPods(w, fmt.Sprintf(`max by (cluster, namespace, pod, container, reason) (kube_pod_init_container_status_waiting_reason{cluster=%s,reason!="ContainerCreating"} == 1)`, c)))
	b.instant("terminated", inPods(w, fmt.Sprintf(`max by (cluster, namespace, pod, container, reason) (kube_pod_container_status_last_terminated_timestamp{cluster=%s} * on (cluster, namespace, pod, container) group_left(reason) (kube_pod_container_status_last_terminated_reason{cluster=%s,reason!="Completed"} == 1))`, c, c)))
	b.instant("exit_code", inPods(w, fmt.Sprintf("max by (cluster, namespace, pod, container) (kube_pod_container_status_last_terminated_exitcode{cluster=%s})", c)))
	// Memory kills inside a container's cgroup, whether or not the container died.
	b.instant("oom_events", inPods(w, fmt.Sprintf("sum by (cluster, namespace, pod, container) (%s) > 0", oomKills(w, r.Duration, b.days()))))
	// Rightsizing
	ctr := fmt.Sprintf(`{cluster=%s,component="cadvisor",container!="",container!="POD"}`, c)
	by := "cluster, namespace, pod, container"
	b.instant("req_cpu", inPods(w, fmt.Sprintf(`sum by (%s) (kube_pod_container_resource_requests{cluster=%s,resource="cpu"})`, by, c)))
	b.instant("lim_cpu", inPods(w, fmt.Sprintf(`sum by (%s) (kube_pod_container_resource_limits{cluster=%s,resource="cpu"})`, by, c)))
	b.instant("req_mem", inPods(w, fmt.Sprintf(`sum by (%s) (kube_pod_container_resource_requests{cluster=%s,resource="memory"})`, by, c)))
	b.instant("lim_mem", inPods(w, fmt.Sprintf(`sum by (%s) (kube_pod_container_resource_limits{cluster=%s,resource="memory"})`, by, c)))
	cpu := "container_cpu_usage_seconds_total" + ctr
	// Over the time the container was there: each restart is a series of its
	// own, and their rates over seconds added up to 2,000 times the cores a
	// container that keeps restarting used (2026-12-23).
	cores := func(window string) string {
		return fmt.Sprintf("sum by (%[1]s) (increase(%[2]s[%[3]s])) / clamp_min(max by (%[1]s) (tlast_over_time(%[2]s[%[3]s])) - min by (%[1]s) (tfirst_over_time(%[2]s[%[3]s])), 15)", by, cpu, window)
	}
	cpuAvg := cores(window)
	cpuPeak := fmt.Sprintf("max_over_time(sum by (%s) (rate(%s[5m]))[%s:%s])", by, cpu, window, promDuration(r.Step))
	memPeak := fmt.Sprintf("max_over_time(container_memory_working_set_bytes%s[%s])", ctr, window)
	if b.days() {
		// The last hours beside the points: a pod younger than them has none.
		sel := nodeSelector(w)
		cpuAvg = fmt.Sprintf("avg_over_time(%s%s[%s]) or %s", dayCPU, sel, window, cores(promDuration(dayTail)))
		cpuPeak = fmt.Sprintf(`max by (%s) (label_replace(max_over_time(%s%s[%s]), "part", "hours", "", "") or max_over_time(sum by (%s) (rate(%s[5m]))[%s:5m]))`,
			by, dayCPUPeak, sel, window, by, cpu, promDuration(dayTail))
		memPeak = overDays("max_over_time", dayMemoryPeak+sel, "max_over_time", "container_memory_working_set_bytes"+ctr, r.Duration)
	}
	b.instant("cpu_avg", inPods(w, cpuAvg))
	b.instant("cpu_peak", inPods(w, cpuPeak))
	b.instant("mem_peak", inPods(w, fmt.Sprintf("max by (%s) (%s)", by, memPeak)))
	if err := b.wait(); err != nil {
		return nil, err
	}
	out := &Kubernetes{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), Nodes: []NodeRow{}, Controllers: []ControllerRow{}, Jobs: []JobRow{},
		CronJobs: []CronJobRow{}, PVCs: []PVCRow{}, PDBs: []PDBRow{}, HPAs: []HPARow{}, Issues: []ContainerIssue{}, OOMEvents: []ContainerOOM{}, Rightsizing: []RightsizeRow{}}
	byNode := func(name string) map[string]float64 { return byLabel(b.samples[name], "node") }
	cpuAlloc, memAlloc, reqCPU, reqMem, pods := byNode("node_cpu"), byNode("node_mem"), byNode("node_req_cpu"), byNode("node_req_mem"), byNode("node_pods")
	nodes := map[string]*NodeRow{}
	for _, sample := range b.samples["node_info"] {
		n := sample.Labels["node"]
		nodes[n] = &NodeRow{Node: n, Kubelet: sample.Labels["kubelet_version"], OS: sample.Labels["os_image"], Pressure: []string{}, Roles: []string{},
			CPUAlloc: lookup(cpuAlloc, n), MemoryAlloc: lookup(memAlloc, n), CPURequested: lookup(reqCPU, n), MemoryRequested: lookup(reqMem, n), Pods: int(pods[n])}
	}
	for _, sample := range b.samples["node_cond"] {
		if n := nodes[sample.Labels["node"]]; n != nil {
			if cond := sample.Labels["condition"]; cond == "Ready" {
				n.Ready = true
			} else {
				n.Pressure = append(n.Pressure, cond)
			}
		}
	}
	for _, sample := range b.samples["node_role"] {
		if n := nodes[sample.Labels["node"]]; n != nil && sample.Labels["role"] != "" {
			n.Roles = append(n.Roles, sample.Labels["role"])
		}
	}
	for _, sample := range b.samples["node_unsched"] {
		if n := nodes[sample.Labels["node"]]; n != nil {
			n.Unschedulable = true
		}
	}
	for _, n := range nodes {
		sort.Strings(n.Roles)
		sort.Strings(n.Pressure)
		out.Nodes = append(out.Nodes, *n)
	}
	sort.Slice(out.Nodes, func(i, j int) bool { return out.Nodes[i].Node < out.Nodes[j].Node })

	controllers := func(kind, label, desired, ready string) {
		readyBy := map[string]float64{}
		for _, sample := range b.samples[ready] {
			readyBy[objKey(sample.Labels, label)] = sample.Value
		}
		for _, sample := range b.samples[desired] {
			out.Controllers = append(out.Controllers, ControllerRow{Kind: kind, Namespace: sample.Labels["namespace"], Name: sample.Labels[label],
				Desired: int(sample.Value), Ready: int(readyBy[objKey(sample.Labels, label)])})
		}
	}
	controllers("StatefulSet", "statefulset", "sts_desired", "sts_ready")
	controllers("DaemonSet", "daemonset", "ds_desired", "ds_ready")
	sort.Slice(out.Controllers, func(i, j int) bool {
		a, b := out.Controllers[i], out.Controllers[j]
		return a.Kind+a.Namespace+a.Name < b.Kind+b.Namespace+b.Name
	})

	jobValue := func(name string) map[string]float64 {
		m := map[string]float64{}
		for _, sample := range b.samples["job_"+name] {
			m[objKey(sample.Labels, "job_name")] = sample.Value
		}
		return m
	}
	active, succeeded, failed, started, completed := jobValue("active"), jobValue("succeeded"), jobValue("failed"), jobValue("start_time"), jobValue("completion_time")
	owners := map[string]string{}
	for _, sample := range b.samples["job_owner"] {
		if o := sample.Labels["owner_name"]; o != "" && o != "<none>" {
			owners[objKey(sample.Labels, "job_name")] = o
		}
	}
	for k, v := range started {
		parts := strings.SplitN(k, "/", 2)
		out.Jobs = append(out.Jobs, JobRow{Namespace: parts[0], Name: parts[1], Owner: owners[k], Active: int(active[k]), Succeeded: int(succeeded[k]),
			Failed: int(failed[k]), Started: unixTime(v), Completed: unixTime(completed[k])})
	}
	sort.Slice(out.Jobs, func(i, j int) bool {
		a, b := out.Jobs[i].Started, out.Jobs[j].Started
		if a == nil || b == nil {
			return a != nil
		}
		return a.After(*b)
	})
	if len(out.Jobs) > 50 {
		out.Jobs = out.Jobs[:50]
	}

	cron := func(name string) map[string]float64 {
		m := map[string]float64{}
		for _, sample := range b.samples["cron_"+name] {
			m[objKey(sample.Labels, "cronjob")] = sample.Value
		}
		return m
	}
	suspend, cronActive, lastSched, lastOK, next := cron("spec_suspend"), cron("status_active"), cron("status_last_schedule_time"), cron("status_last_successful_time"), cron("next_schedule_time")
	for _, sample := range b.samples["cron_info"] {
		k := objKey(sample.Labels, "cronjob")
		out.CronJobs = append(out.CronJobs, CronJobRow{Namespace: sample.Labels["namespace"], Name: sample.Labels["cronjob"], Schedule: sample.Labels["schedule"],
			Suspended: suspend[k] == 1, Active: int(cronActive[k]), LastSchedule: unixTime(lastSched[k]), LastSuccessful: unixTime(lastOK[k]), NextSchedule: unixTime(next[k])})
	}
	sort.Slice(out.CronJobs, func(i, j int) bool {
		return out.CronJobs[i].Namespace+out.CronJobs[i].Name < out.CronJobs[j].Namespace+out.CronJobs[j].Name
	})

	phases, sizes := map[string]string{}, map[string]float64{}
	used, capacity := map[string]float64{}, map[string]float64{}
	for _, sample := range b.samples["pvc_used"] {
		used[objKey(sample.Labels, "persistentvolumeclaim")] = sample.Value
	}
	fullDays := map[string]float64{}
	for _, sample := range b.samples["pvc_full_days"] {
		fullDays[objKey(sample.Labels, "persistentvolumeclaim")] = sample.Value
	}
	for _, sample := range b.samples["pvc_capacity"] {
		capacity[objKey(sample.Labels, "persistentvolumeclaim")] = sample.Value
	}
	for _, sample := range b.samples["pvc_phase"] {
		phases[objKey(sample.Labels, "persistentvolumeclaim")] = sample.Labels["phase"]
	}
	for _, sample := range b.samples["pvc_size"] {
		sizes[objKey(sample.Labels, "persistentvolumeclaim")] = sample.Value
	}
	for _, sample := range b.samples["pvc_info"] {
		k := objKey(sample.Labels, "persistentvolumeclaim")
		out.PVCs = append(out.PVCs, PVCRow{Namespace: sample.Labels["namespace"], Name: sample.Labels["persistentvolumeclaim"],
			StorageClass: sample.Labels["storageclass"], Phase: phases[k], Requested: lookup(sizes, k), Used: lookup(used, k), Capacity: lookup(capacity, k), FullDays: lookup(fullDays, k)})
	}
	sort.Slice(out.PVCs, func(i, j int) bool {
		return out.PVCs[i].Namespace+out.PVCs[i].Name < out.PVCs[j].Namespace+out.PVCs[j].Name
	})

	pdbValue := func(name string) map[string]float64 {
		m := map[string]float64{}
		for _, sample := range b.samples[name] {
			m[objKey(sample.Labels, "poddisruptionbudget")] = sample.Value
		}
		return m
	}
	expected, healthy, desired := pdbValue("pdb_expected"), pdbValue("pdb_healthy"), pdbValue("pdb_desired")
	for _, sample := range b.samples["pdb_allowed"] {
		k := objKey(sample.Labels, "poddisruptionbudget")
		out.PDBs = append(out.PDBs, PDBRow{Namespace: sample.Labels["namespace"], Name: sample.Labels["poddisruptionbudget"], Expected: int(expected[k]),
			CurrentHealthy: int(healthy[k]), DesiredHealthy: int(desired[k]), DisruptionsAllowed: int(sample.Value)})
	}
	sort.Slice(out.PDBs, func(i, j int) bool {
		a, b := out.PDBs[i], out.PDBs[j]
		if a.Blocking() != b.Blocking() {
			return a.Blocking()
		}
		return a.Namespace+a.Name < b.Namespace+b.Name
	})

	hpaValue := func(name string) map[string]float64 {
		m := map[string]float64{}
		for _, sample := range b.samples[name] {
			m[objKey(sample.Labels, "horizontalpodautoscaler")] = sample.Value
		}
		return m
	}
	hpaMin, hpaMax, hpaCurrent, hpaDesired := hpaValue("hpa_min"), hpaValue("hpa_max"), hpaValue("hpa_current"), hpaValue("hpa_desired")
	conditions := map[string]map[string]*bool{}
	for _, sample := range b.samples["hpa_condition"] {
		k := objKey(sample.Labels, "horizontalpodautoscaler")
		if conditions[k] == nil {
			conditions[k] = map[string]*bool{}
		}
		switch strings.ToLower(sample.Labels["status"]) {
		case "true":
			yes := true
			conditions[k][sample.Labels["condition"]] = &yes
		case "false":
			no := false
			conditions[k][sample.Labels["condition"]] = &no
		}
	}
	for _, sample := range b.samples["hpa_info"] {
		k := objKey(sample.Labels, "horizontalpodautoscaler")
		out.HPAs = append(out.HPAs, HPARow{Namespace: sample.Labels["namespace"], Name: sample.Labels["horizontalpodautoscaler"],
			TargetKind: sample.Labels["scaletargetref_kind"], TargetName: sample.Labels["scaletargetref_name"],
			Min: int(hpaMin[k]), Max: int(hpaMax[k]), Current: int(hpaCurrent[k]), Desired: int(hpaDesired[k]),
			AbleToScale: conditions[k]["AbleToScale"], ScalingActive: conditions[k]["ScalingActive"], ScalingLimited: conditions[k]["ScalingLimited"]})
	}
	sort.Slice(out.HPAs, func(i, j int) bool {
		a, b := out.HPAs[i], out.HPAs[j]
		if a.NeedsAttention() != b.NeedsAttention() {
			return a.NeedsAttention()
		}
		return a.Namespace+"/"+a.Name < b.Namespace+"/"+b.Name
	})

	exitCodes := map[string]float64{}
	for _, sample := range b.samples["exit_code"] {
		exitCodes[containerKey(sample.Labels)] = sample.Value
	}
	rangeStart := float64(b.at.Add(-r.Duration).Unix())
	for _, sample := range b.samples["waiting"] {
		l := sample.Labels
		out.Issues = append(out.Issues, ContainerIssue{Namespace: l["namespace"], Pod: l["pod"], Container: l["container"], State: "waiting", Reason: l["reason"]})
		if l["reason"] == "CrashLoopBackOff" {
			out.CrashLooping++
		}
	}
	for _, sample := range b.samples["init_waiting"] {
		l := sample.Labels
		out.Issues = append(out.Issues, ContainerIssue{Namespace: l["namespace"], Pod: l["pod"], Container: l["container"], State: "waiting", Init: true, Reason: l["reason"]})
		if l["reason"] == "CrashLoopBackOff" {
			out.CrashLooping++
		}
	}
	for _, sample := range b.samples["terminated"] {
		l := sample.Labels
		if sample.Value < rangeStart {
			continue
		}
		issue := ContainerIssue{Namespace: l["namespace"], Pod: l["pod"], Container: l["container"], State: "terminated", Reason: l["reason"], At: unixTime(sample.Value)}
		issue.ExitCode = lookup(exitCodes, containerKey(l))
		out.Issues = append(out.Issues, issue)
		if l["reason"] == "OOMKilled" {
			out.OOMKilled++
		}
	}
	sort.Slice(out.Issues, func(i, j int) bool {
		a, b := out.Issues[i], out.Issues[j]
		if (a.At == nil) != (b.At == nil) {
			return a.At == nil
		}
		if a.At != nil && !a.At.Equal(*b.At) {
			return a.At.After(*b.At)
		}
		return containerKey(map[string]string{"namespace": a.Namespace, "pod": a.Pod, "container": a.Container}) <
			containerKey(map[string]string{"namespace": b.Namespace, "pod": b.Pod, "container": b.Container})
	})

	for _, sample := range b.samples["oom_events"] {
		l := sample.Labels
		if sample.Value > 0 {
			out.OOMEvents = append(out.OOMEvents, ContainerOOM{Namespace: l["namespace"], Pod: l["pod"], Container: l["container"], Kills: sample.Value})
		}
	}
	sort.Slice(out.OOMEvents, func(i, j int) bool {
		a, b := out.OOMEvents[i], out.OOMEvents[j]
		if a.Kills != b.Kills {
			return a.Kills > b.Kills
		}
		return a.Namespace+a.Pod+a.Container < b.Namespace+b.Pod+b.Container
	})

	per := func(name string) map[string]float64 {
		m := map[string]float64{}
		for _, sample := range b.samples[name] {
			m[containerKey(sample.Labels)] = sample.Value
		}
		return m
	}
	reqC, limC, reqM, limM, avgC, peakC := per("req_cpu"), per("lim_cpu"), per("req_mem"), per("lim_mem"), per("cpu_avg"), per("cpu_peak")
	for _, sample := range b.samples["mem_peak"] {
		l := sample.Labels
		k := containerKey(l)
		row := RightsizeRow{Namespace: l["namespace"], Pod: l["pod"], Container: l["container"], CPURequest: lookup(reqC, k), CPULimit: lookup(limC, k),
			CPUAvg: lookup(avgC, k), CPUPeak: lookup(peakC, k), MemoryRequest: lookup(reqM, k), MemoryLimit: lookup(limM, k), MemoryPeak: number(sample.Value)}
		row.CPUAdvice = advice(row.CPURequest, row.CPULimit, row.CPUPeak, 0.01, false)
		row.MemoryAdvice = advice(row.MemoryRequest, row.MemoryLimit, row.MemoryPeak, 16<<20, true)
		out.Rightsizing = append(out.Rightsizing, row)
	}
	rank := map[string]int{"under": 0, "missing": 1, "over": 2, "": 3}
	sort.Slice(out.Rightsizing, func(i, j int) bool {
		a, b := out.Rightsizing[i], out.Rightsizing[j]
		ra, rb := min(rank[a.CPUAdvice], rank[a.MemoryAdvice]), min(rank[b.CPUAdvice], rank[b.MemoryAdvice])
		if ra != rb {
			return ra < rb
		}
		return a.Namespace+a.Pod+a.Container < b.Namespace+b.Pod+b.Container
	})
	return out, nil
}

// advice compares a container's peak use with its request and limit. floor
// ignores requests too small to matter (10m CPU, 16 MiB).
// advice judges one resource of a container. A CPU limit is optional: running
// without one is common practice (it avoids throttling), so only a missing CPU
// request counts as missing; memory needs both, since without a limit a leak
// takes the node.
func advice(request, limit, peak *float64, floor float64, needLimit bool) string {
	if peak == nil {
		return ""
	}
	hasLimit := limit != nil && *limit > 0
	if request == nil || *request <= 0 || (needLimit && !hasLimit) {
		return "missing"
	}
	if *peak > *request || (hasLimit && *peak > 0.9**limit) {
		return "under"
	}
	if *request > floor && *peak < 0.3**request {
		return "over"
	}
	return ""
}
