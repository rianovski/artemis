package artemis

import (
	"context"
	"fmt"
	"net"
	"sort"
	"strings"
	"sync"
	"time"
)

// Phase 15.2: the Linked panel of a service page. One answer for everything
// a service is connected to: who calls it, what it calls (by name, never by
// address), the workloads, pods and nodes it runs on, and the database
// operations it makes. Ownership comes from the catalog, which the HTTP
// handler adds.

// LinkedWorkload is a Deployment, StatefulSet or other controller that owns
// some of the service's pods.
type LinkedWorkload struct {
	Namespace string `json:"namespace"`
	Name      string `json:"name"`
	Kind      string `json:"kind"`
	Pods      int    `json:"pods"`
	Running   int    `json:"running"`
	// Desired and Available come from the Deployment; nil for other kinds.
	Desired   *int `json:"desired"`
	Available *int `json:"available"`
}

// LinkedPod is one pod of the service.
type LinkedPod struct {
	Namespace string `json:"namespace"`
	Pod       string `json:"pod"`
	Node      string `json:"node"`
	Phase     string `json:"phase"`
	Restarts  int    `json:"restarts"`
	Owner     string `json:"owner"`
}

// LinkedNode is a node running some of the service's pods.
type LinkedNode struct {
	Node string `json:"node"`
	Pods int    `json:"pods"`
}

// LinkedOperation is a database call the service makes often.
type LinkedOperation struct {
	System    string  `json:"system"`
	Operation string  `json:"operation"`
	Table     string  `json:"table"`
	CallsPS   float64 `json:"calls_per_sec"`
}

// ServiceLinks is the Linked panel.
type ServiceLinks struct {
	Workspace    Workspace         `json:"workspace"`
	Range        string            `json:"range"`
	GeneratedAt  time.Time         `json:"generated_at"`
	Service      ServiceRow        `json:"service"`
	Callers      []DependencyRow   `json:"callers"`
	Dependencies []DependencyRow   `json:"dependencies"`
	Workloads    []LinkedWorkload  `json:"workloads"`
	Pods         []LinkedPod       `json:"pods"`
	Nodes        []LinkedNode      `json:"nodes"`
	Operations   []LinkedOperation `json:"operations"`
	// Pending names the parts still being read, Unavailable those that could
	// not be ("operations").
	Pending     []string `json:"pending,omitempty"`
	Unavailable []string `json:"unavailable,omitempty"`
}

// maxLinkedOperations keeps the databases list short: the heaviest few.
const maxLinkedOperations = 5

// ServiceLinksOf reads a service's connections. An unknown service answers
// ErrUnknownService, as the service page does.
func (s *Service) ServiceLinksOf(ctx context.Context, w Workspace, name string, r Range) (*ServiceLinks, error) {
	if !ValidLabel(name) {
		return nil, ErrUnknownService
	}
	key := "service-links|" + w.Key() + "|" + name + "|" + r.Key
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.serviceLinksRead(ctx, w, name, r, key) })
	if err != nil {
		return nil, err
	}
	return value.(*ServiceLinks), nil
}

func (s *Service) serviceLinksRead(ctx context.Context, w Workspace, name string, r Range, key string) (*ServiceLinks, error) {
	// The reads do not depend on each other: run together, the panel waits
	// for the slowest instead of their sum. isJobGroup reads the kept overview.
	group := s.isJobGroup(ctx, w, r, name)
	tagMatch := "service=" + quote(name)
	if group {
		tagMatch = "service=~" + quote(jobRunPattern(name))
	}
	var (
		linked    *serviceConnections
		workloads *Workloads
		errs      [3]error
		wg        sync.WaitGroup
	)
	b := s.newBatch(ctx, r)
	b.instant("pods", fmt.Sprintf(`group by (namespace, pod) (artemis_pod_tags{cluster=%s,project=%s,%s})`, quote(w.Cluster), quote(w.Project), tagMatch))
	// The operations come from stored traces, 8 s over a week against 3 s for
	// the rest (2026-12-23): the panel shows the rest meanwhile.
	var operationsErr error
	operations := make(chan []LinkedOperation, 1)
	go func() {
		var found []LinkedOperation
		found, operationsErr = s.serviceOperations(ctx, w, name, group, r)
		operations <- found
	}()
	wg.Add(3)
	go func() { defer wg.Done(); linked, errs[0] = s.connectionsOf(ctx, w, name, r) }()
	go func() { defer wg.Done(); workloads, errs[1] = s.workloadTables(ctx, w, r) }()
	go func() { defer wg.Done(); errs[2] = b.wait() }()
	wg.Wait()
	for _, err := range errs {
		if err != nil {
			return nil, err
		}
	}
	mine := map[string]bool{}
	for _, sample := range b.samples["pods"] {
		mine[podKey(sample.Labels)] = true
	}
	out := &ServiceLinks{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), Service: linked.row,
		Callers: linked.up, Dependencies: linked.down,
		Workloads: []LinkedWorkload{}, Pods: []LinkedPod{}, Nodes: []LinkedNode{}, Operations: []LinkedOperation{}}
	deployments := map[string]DeploymentRow{}
	for _, d := range workloads.Deployments {
		deployments[d.Namespace+"/"+d.Name] = d
	}
	wl := map[string]*LinkedWorkload{}
	nodes := map[string]int{}
	for _, pod := range workloads.Pods {
		if !mine[pod.Namespace+"/"+pod.Pod] {
			continue
		}
		out.Pods = append(out.Pods, LinkedPod{Namespace: pod.Namespace, Pod: pod.Pod, Node: pod.Node, Phase: pod.Phase, Restarts: pod.Restarts, Owner: pod.Owner})
		if pod.Node != "" {
			nodes[pod.Node]++
		}
		if pod.Owner == "" {
			continue
		}
		k := pod.Namespace + "/" + pod.OwnerKind + "/" + pod.Owner
		item := wl[k]
		if item == nil {
			item = &LinkedWorkload{Namespace: pod.Namespace, Name: pod.Owner, Kind: pod.OwnerKind}
			if d, ok := deployments[pod.Namespace+"/"+pod.Owner]; ok && pod.OwnerKind == "Deployment" {
				desired, available := d.Desired, d.Available
				item.Desired, item.Available = &desired, &available
			}
			wl[k] = item
		}
		item.Pods++
		if pod.Phase == "Running" {
			item.Running++
		}
	}
	for _, item := range wl {
		out.Workloads = append(out.Workloads, *item)
	}
	sort.Slice(out.Workloads, func(i, j int) bool {
		return out.Workloads[i].Namespace+"/"+out.Workloads[i].Name < out.Workloads[j].Namespace+"/"+out.Workloads[j].Name
	})
	for node, n := range nodes {
		out.Nodes = append(out.Nodes, LinkedNode{Node: node, Pods: n})
	}
	sort.Slice(out.Nodes, func(i, j int) bool { return out.Nodes[i].Node < out.Nodes[j].Node })
	soFar := *out
	soFar.Pending = []string{"operations"}
	publishPart(ctx, &soFar)
	out.Operations = <-operations
	if operationsErr != nil {
		if ctx.Err() != nil {
			return nil, ctx.Err()
		}
		out.Unavailable = []string{"operations"}
		leftOut(ctx)
	}
	return out, nil
}

// serviceOperationsTraceQL is the rate of the service's database client
// spans by operation and table.
func serviceOperationsTraceQL(w Workspace, service string, group bool) string {
	return "{ " + traceQLWorkspace(w) + " && " + traceServiceCond(service, group) + " && kind=client && span.db.operation.name != nil } | rate() by " +
		"(span.db.system.name, span.db.system, span.db.operation.name, span.db.collection.name)"
}

// operationsWait is how long the trace store may take over the operations,
// which come after the rest of the panel. At 8 s a week of a busy service was
// cut off and shown as no database calls (2026-12-23).
const operationsWait = 25 * time.Second

// serviceOperations lists the service's heaviest database operations, over at
// most 7 days.
func (s *Service) serviceOperations(ctx context.Context, w Workspace, service string, group bool, r Range) ([]LinkedOperation, error) {
	if s.lt == nil {
		return []LinkedOperation{}, nil
	}
	span := r.Duration
	if span > tempoMetricsMax {
		span = tempoMetricsMax
	}
	end := s.endOf(r)
	ctx, cancel := context.WithTimeout(ctx, operationsWait)
	defer cancel()
	series, err := s.lt.TempoMetrics(ctx, serviceOperationsTraceQL(w, service, group), end.Add(-span), end, stepFor(span))
	if err != nil {
		return []LinkedOperation{}, err
	}
	return operationsFrom(series), nil
}

// operationsFrom turns the TraceQL series into the top operations.
func operationsFrom(series []Series) []LinkedOperation {
	out := []LinkedOperation{}
	for _, se := range series {
		op := spanLabel(se.Labels, "span.db.operation.name")
		if op == "" {
			continue
		}
		system := normalizeSystem(spanLabel(se.Labels, "span.db.system.name"))
		if system == "" {
			system = normalizeSystem(spanLabel(se.Labels, "span.db.system"))
		}
		table := spanLabel(se.Labels, "span.db.collection.name")
		if net.ParseIP(table) != nil || !dbNameSafe.MatchString(strings.ReplaceAll(table, ".", "_")) {
			table = ""
		}
		if !dbNameSafe.MatchString(strings.ReplaceAll(op, " ", "_")) {
			continue
		}
		total := 0.0
		for _, p := range se.Points {
			total += p.V
		}
		if len(se.Points) > 0 {
			total /= float64(len(se.Points))
		}
		if total <= 0 {
			continue
		}
		out = append(out, LinkedOperation{System: system, Operation: strings.ToUpper(op), Table: table, CallsPS: total})
	}
	sort.Slice(out, func(i, j int) bool {
		if out[i].CallsPS != out[j].CallsPS {
			return out[i].CallsPS > out[j].CallsPS
		}
		return out[i].Operation+out[i].Table < out[j].Operation+out[j].Table
	})
	if len(out) > maxLinkedOperations {
		out = out[:maxLinkedOperations]
	}
	return out
}
