package mcpserver

import (
	"context"
	"errors"
	"net/http"
	"net/url"
	"strconv"
	"strings"

	"github.com/modelcontextprotocol/go-sdk/mcp"
)

// What tools take. The jsonschema tags are the descriptions assistants read.

type inWorkspace struct {
	Cluster string `json:"cluster" jsonschema:"cluster from list_workspaces"`
	Project string `json:"project" jsonschema:"project from list_workspaces"`
}

type inRange struct {
	inWorkspace
	Range string `json:"range,omitempty" jsonschema:"15m, 1h (default), 6h, 24h, 7d, 15d, 30d, 90d, 180d, 1y, or abs:<from>-<to> in unix seconds"`
}

type inList struct {
	inRange
	Contains string `json:"contains,omitempty" jsonschema:"keep only rows that mention this text, any case"`
}

type inService struct {
	inRange
	Service string `json:"service" jsonschema:"service name from list_services"`
	Compare string `json:"compare,omitempty" jsonschema:"also read the same period a day or a week earlier: day or week"`
}

type inLogs struct {
	inRange
	Service string `json:"service,omitempty" jsonschema:"only this service"`
	Level   string `json:"level,omitempty" jsonschema:"only this level, such as error or warn"`
	Text    string `json:"text,omitempty" jsonschema:"only lines containing this text"`
	Search  string `json:"search,omitempty" jsonschema:"search syntax: key:value terms, - to exclude, quotes for phrases. Keys: service, namespace, pod, container, env, host, level, trace_id, or any attribute. Example: namespace:orders level:error -\"health check\""`
	TraceID string `json:"trace_id,omitempty" jsonschema:"only lines of this trace"`
	Before  string `json:"before,omitempty" jsonschema:"only lines older than this RFC 3339 time, to page back"`
}

type inPatterns struct {
	inRange
	Service string `json:"service,omitempty" jsonschema:"only this service"`
	Level   string `json:"level,omitempty" jsonschema:"only this level, such as error or warn"`
	Text    string `json:"text,omitempty" jsonschema:"only lines containing this text"`
	Search  string `json:"search,omitempty" jsonschema:"search syntax, as in search_logs"`
}

type inTraces struct {
	inRange
	Service    string `json:"service,omitempty" jsonschema:"only traces through this service"`
	ErrorsOnly bool   `json:"errors_only,omitempty" jsonschema:"only failed traces"`
	MinMs      int    `json:"min_ms,omitempty" jsonschema:"only traces at least this many milliseconds long, 0 to 600000"`
	Search     string `json:"search,omitempty" jsonschema:"search syntax: key:value terms over span attributes, - to exclude. Example: http.response.status_code:500"`
}

type inTrace struct {
	inWorkspace
	TraceID string `json:"trace_id" jsonschema:"trace id from search_traces, a log line or an error"`
}

type inError struct {
	inRange
	ID string `json:"id" jsonschema:"id of the error in list_errors, read with the same range"`
}

type inMetrics struct {
	inWorkspace
	Contains string `json:"contains,omitempty" jsonschema:"keep only metrics that mention this text; there can be thousands"`
	Metric   string `json:"metric,omitempty" jsonschema:"a metric's exact name, to list its labels and their values instead"`
}

type metricFilter struct {
	Label string `json:"label"`
	Op    string `json:"op" jsonschema:"one of =, !=, =~ and !~"`
	Value string `json:"value"`
}

type inMetric struct {
	inRange
	Metric      string         `json:"metric" jsonschema:"exact name from list_metrics"`
	Aggregation string         `json:"aggregation,omitempty" jsonschema:"avg (default), sum, min, max or count"`
	Function    string         `json:"function,omitempty" jsonschema:"auto (default), none, rate, p50, p90, p95 or p99"`
	GroupBy     []string       `json:"group_by,omitempty" jsonschema:"labels to split by, at most 4"`
	Filters     []metricFilter `json:"filters,omitempty" jsonschema:"label filters, at most 10"`
}

type inIncidents struct {
	inWorkspace
	ID int64 `json:"id,omitempty" jsonschema:"one incident's id, to read only that one"`
}

type inOpenIncident struct {
	inWorkspace
	Title    string `json:"title" jsonschema:"what is broken, in one line"`
	Severity string `json:"severity" jsonschema:"critical, high, medium or low"`
	Service  string `json:"service,omitempty" jsonschema:"the affected service"`
	Summary  string `json:"summary,omitempty" jsonschema:"what is known: impact, evidence, suspected cause"`
	Assignee string `json:"assignee,omitempty" jsonschema:"username who takes it"`
	IssueID  string `json:"issue_id,omitempty" jsonschema:"id of the get_health issue it is opened for"`
}

type inUpdateIncident struct {
	inWorkspace
	ID       int64  `json:"id" jsonschema:"id from list_incidents"`
	Status   string `json:"status,omitempty" jsonschema:"acknowledged, resolved, or open to reopen it"`
	Severity string `json:"severity,omitempty" jsonschema:"critical, high, medium or low"`
	Assignee string `json:"assignee,omitempty" jsonschema:"username who takes it"`
	Note     string `json:"note,omitempty" jsonschema:"a line for the timeline"`
}

type inErrorStatus struct {
	inWorkspace
	ID     string `json:"id" jsonschema:"id of the error in list_errors"`
	Status string `json:"status" jsonschema:"open, ignored or resolved"`
}

// params builds a query; empty values are left out.
func (w inWorkspace) params(pairs ...string) url.Values {
	q := url.Values{"cluster": {w.Cluster}, "project": {w.Project}}
	for i := 0; i+1 < len(pairs); i += 2 {
		if pairs[i+1] != "" {
			q.Set(pairs[i], pairs[i+1])
		}
	}
	return q
}

func (r inRange) params(pairs ...string) url.Values {
	return r.inWorkspace.params(append(pairs, "range", r.Range)...)
}

func tool[In any](s *server, srv *mcp.Server, t *mcp.Tool, call func(In) (apiCall, error)) {
	mcp.AddTool(srv, t, func(ctx context.Context, req *mcp.CallToolRequest, in In) (*mcp.CallToolResult, any, error) {
		c, err := call(in)
		if err != nil {
			return nil, nil, err
		}
		return s.run(ctx, req, c)
	})
}

func reads(name, title, description string) *mcp.Tool {
	closed := false
	return &mcp.Tool{Name: name, Title: title, Description: description,
		Annotations: &mcp.ToolAnnotations{Title: title, ReadOnlyHint: true, OpenWorldHint: &closed}}
}

func writes(name, title, description string, destructive bool) *mcp.Tool {
	closed := false
	return &mcp.Tool{Name: name, Title: title, Description: description,
		Annotations: &mcp.ToolAnnotations{Title: title, DestructiveHint: &destructive, OpenWorldHint: &closed}}
}

// listTool is a page read as a table: rows, without the charts beside them.
func listTool(s *server, srv *mcp.Server, t *mcp.Tool, page, view string, drop ...string) {
	tool(s, srv, t, func(in inList) (apiCall, error) {
		return apiCall{page: page, query: in.params(), view: view, contains: in.Contains, drop: drop}, nil
	})
}

func (s *server) addReadTools(srv *mcp.Server) {
	tool(s, srv, reads("list_workspaces", "List workspaces",
		"Lists the workspaces (cluster and project pairs) you may read, with how many services and hosts report in each. Call it first: every other tool needs a cluster and project from here."),
		func(struct{}) (apiCall, error) {
			return apiCall{page: "workspaces", drop: []string{"mobile_intake", "can_manage"}}, nil
		})

	tool(s, srv, reads("get_health", "What needs attention",
		"What is wrong right now: issues ranked by severity, each with its signals (errors, latency, monitors, SLOs, pods, hosts, security), when it began and the releases near it. The best first call for \"is anything broken?\" and for finding a cause."),
		func(in inRange) (apiCall, error) {
			return apiCall{page: "health", query: in.params(), view: "home"}, nil
		})

	listTool(s, srv, reads("list_services", "List services",
		"Lists services with request rate, error percentage and latency."), "overview", "overview", "traffic", "errors", "latency")

	tool(s, srv, reads("get_service", "Service detail",
		"One service in depth: traffic, errors and latency over time, its endpoints, dependencies, versions and pods."),
		func(in inService) (apiCall, error) {
			return apiCall{page: "service", query: in.params("service", in.Service, "compare", in.Compare), view: "overview", link: url.Values{"service": {in.Service}}}, nil
		})

	listTool(s, srv, reads("get_service_map", "Service map",
		"Which services, databases and queues call each other, with rate, errors and latency per call path. Use it to see what a failing service affects or depends on."), "map", "map")

	listTool(s, srv, reads("list_errors", "List errors",
		"Lists errors grouped by service, operation and message, with counts, first and last time seen, and triage status."), "errors", "errors")

	tool(s, srv, reads("get_error", "Error detail",
		"One error from list_errors in depth: sample traces, stack trace, affected versions and pods."),
		func(in inError) (apiCall, error) {
			return apiCall{page: "issue", query: in.params(), errorID: in.ID, view: "errors"}, nil
		})

	tool(s, srv, reads("search_logs", "Search logs",
		"Searches log lines, newest first. For a noisy service call get_log_patterns first."),
		func(in inLogs) (apiCall, error) {
			return apiCall{page: "logs", view: "logs", query: in.params("service", in.Service, "level", in.Level, "q", in.Text, "search", in.Search, "trace_id", in.TraceID, "before", in.Before)}, nil
		})

	tool(s, srv, reads("get_log_patterns", "Log patterns",
		"Groups similar log lines into patterns with counts: what a service is mostly saying, without reading every line."),
		func(in inPatterns) (apiCall, error) {
			return apiCall{page: "log-patterns", view: "logs", query: in.params("service", in.Service, "level", in.Level, "q", in.Text, "search", in.Search)}, nil
		})

	tool(s, srv, reads("search_traces", "Search traces",
		"Finds traces (requests followed across services) by service, failure, duration or attribute. Open one with get_trace."),
		func(in inTraces) (apiCall, error) {
			failed, min := "", ""
			if in.ErrorsOnly {
				failed = "1"
			}
			if in.MinMs != 0 {
				min = strconv.Itoa(in.MinMs)
			}
			return apiCall{page: "traces", view: "traces", query: in.params("service", in.Service, "errors", failed, "min_ms", min, "search", in.Search)}, nil
		})

	tool(s, srv, reads("get_trace", "Trace detail",
		"Every span of one trace: which call was slow or failed, and with what message."),
		func(in inTrace) (apiCall, error) {
			return apiCall{page: "trace", query: in.params("trace_id", in.TraceID), view: "traces", link: url.Values{"trace": {in.TraceID}}}, nil
		})

	listTool(s, srv, reads("list_deployments", "List deployments",
		"Lists the versions each service ran and when each was first seen. Compare with when a problem began."), "deployments", "deployments", "traffic")

	listTool(s, srv, reads("list_slos", "List SLOs",
		"Lists service level objectives with their target, what was achieved and the error budget left."), "slos", "slos")

	tool(s, srv, reads("list_monitors", "List monitors",
		"Lists alert monitors with their state, and their latest state changes."),
		func(in inWorkspace) (apiCall, error) {
			return apiCall{page: "monitors", query: in.params(), view: "monitors", drop: []string{"templates"}}, nil
		})

	tool(s, srv, reads("list_metrics", "List metrics",
		"Lists the metrics the workspace sends, or with metric set, that metric's labels and values. Use before query_metric."),
		func(in inMetrics) (apiCall, error) {
			if in.Metric != "" {
				return apiCall{page: "metrics-labels", query: in.params("metric", in.Metric), view: "metrics-summary"}, nil
			}
			return apiCall{page: "metrics-catalog", query: in.params(), view: "metrics-summary", contains: in.Contains}, nil
		})

	tool(s, srv, reads("query_metric", "Query a metric",
		"Reads one metric over time, aggregated, filtered and split by labels."),
		func(in inMetric) (apiCall, error) {
			spec := map[string]any{"metric": in.Metric, "aggregation": in.Aggregation, "function": in.Function, "group_by": in.GroupBy, "filters": in.Filters}
			if in.Aggregation == "" {
				spec["aggregation"] = "avg"
			}
			if in.Function == "" {
				spec["function"] = "auto"
			}
			return apiCall{method: http.MethodPost, page: "metrics-query", query: in.params(), body: spec, view: "explorer"}, nil
		})

	listTool(s, srv, reads("list_hosts", "List hosts",
		"Lists hosts with CPU, memory, disk and network use."), "hosts", "hosts", "cpu", "memory")

	listTool(s, srv, reads("list_pods", "List pods",
		"Lists Kubernetes pods and deployments with status, restarts, CPU and memory."), "workloads", "workloads", "cpu", "memory", "pod_cpu", "pod_memory")

	listTool(s, srv, reads("get_kubernetes", "Kubernetes state",
		"Kubernetes nodes, controllers, jobs, volumes, autoscalers and container problems such as crash loops and out-of-memory kills."), "kubernetes", "kubernetes")

	listTool(s, srv, reads("list_events", "List events",
		"Lists events over time: deployments, restarts, Kubernetes warnings, monitor changes."), "events", "events")

	listTool(s, srv, reads("get_databases", "Databases",
		"PostgreSQL, MySQL, SQL Server and Redis instances: load, connections, locks, replication and the heaviest statements."), "databases", "databases")

	listTool(s, srv, reads("get_vulnerabilities", "Vulnerabilities to fix first",
		"Critical and high vulnerabilities in running images, ranked by how exploitable and exposed they are."), "security-priorities", "security")

	tool(s, srv, reads("list_incidents", "List incidents",
		"Lists incidents people are working on, unresolved first, with their timeline. Check it before opening a new one."),
		func(in inIncidents) (apiCall, error) {
			if in.ID != 0 {
				return apiCall{page: "incident", query: in.params("id", strconv.FormatInt(in.ID, 10)), view: "incidents"}, nil
			}
			return apiCall{page: "incidents", query: in.params(), view: "incidents"}, nil
		})
}

func (s *server) addWriteTools(srv *mcp.Server) {
	tool(s, srv, writes("open_incident", "Open an incident",
		"Opens an incident that the whole team sees, in the name of the token's owner. Call list_incidents first so the same problem is not opened twice, and confirm with the person unless they asked for it.", false),
		func(in inOpenIncident) (apiCall, error) {
			body := map[string]any{"title": in.Title, "severity": strings.ToLower(in.Severity), "service": in.Service, "summary": in.Summary, "assignee": in.Assignee, "issue_id": in.IssueID}
			return apiCall{method: http.MethodPost, page: "incident", query: in.params(), body: body, view: "incidents"}, nil
		})

	tool(s, srv, writes("update_incident", "Update an incident",
		"Acknowledges, resolves, reopens, reassigns or adds a note to an incident, in the name of the token's owner. Only change what the person asked for.", true),
		func(in inUpdateIncident) (apiCall, error) {
			if in.ID <= 0 {
				return apiCall{}, errors.New("id is required")
			}
			body := map[string]any{}
			for field, value := range map[string]string{"status": in.Status, "severity": in.Severity, "assignee": in.Assignee, "note": in.Note} {
				if value != "" {
					body[field] = value
				}
			}
			if len(body) == 0 {
				return apiCall{}, errors.New("nothing to change: set status, severity, assignee or note")
			}
			return apiCall{method: http.MethodPatch, page: "incident", query: in.params("id", strconv.FormatInt(in.ID, 10)), body: body, view: "incidents"}, nil
		})

	tool(s, srv, writes("set_error_status", "Triage an error",
		"Marks an error from list_errors as open, ignored or resolved for the whole team. Only when the person asked for it.", true),
		func(in inErrorStatus) (apiCall, error) {
			return apiCall{method: http.MethodPut, page: "issue-status", query: in.params(), body: map[string]any{"id": in.ID, "status": in.Status}, view: "errors"}, nil
		})
}

// addPrompts adds what people can start from in their assistant's menu.
func addPrompts(srv *mcp.Server) {
	srv.AddPrompt(&mcp.Prompt{Name: "find_root_cause", Title: "Find the root cause",
		Description: "Investigate what is wrong now, or a problem you describe, and report the likely cause with evidence.",
		Arguments:   []*mcp.PromptArgument{{Name: "problem", Description: "What you noticed, such as \"checkout is slow since 10:00\". Leave out to start from the worst open issue."}}},
		func(_ context.Context, req *mcp.GetPromptRequest) (*mcp.GetPromptResult, error) {
			problem := "the most severe issue get_health reports"
			if p := strings.TrimSpace(req.Params.Arguments["problem"]); p != "" {
				problem = "this problem: " + p
			}
			text := "Find the root cause of " + problem + `

Use the Artemis tools:
1. list_workspaces, then get_health for the workspace concerned.
2. Fix when it began, and compare that with list_deployments and list_events.
3. Follow the calls with get_service and get_service_map: is the failing service the cause, or something it depends on?
4. Confirm with list_errors, get_trace and search_logs around that time.

Answer with the likely cause, the evidence for it with times and numbers, how sure you are, what it affects, and the next step. Say what you could not check. Link open_in_artemis for each finding. Do not open or change an incident unless I ask.`
			return &mcp.GetPromptResult{Messages: []*mcp.PromptMessage{{Role: "user", Content: &mcp.TextContent{Text: text}}}}, nil
		})
}
