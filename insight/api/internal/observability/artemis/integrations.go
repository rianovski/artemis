package artemis

import (
	"context"
	"fmt"
	"math"
	"sort"
	"strconv"
	"strings"
	"time"
)

// Phase 2: service map, synthetics, databases and queues. The integration
// metrics (blackbox, postgres, redis, rabbitmq, kafka exporters run by the
// agent's artemis-integrations) carry cluster and project labels themselves,
// so they are scoped by selector rather than joined to pods.

func integrationSelector(w Workspace, extra ...string) string {
	parts := append([]string{"cluster=" + quote(w.Cluster), "project=" + quote(w.Project)}, extra...)
	return "{" + strings.Join(parts, ",") + "}"
}

// --- Service map ---

// MapNode is one box on the service map. ID is the peer's stable id (the
// service name for a service); Name is what the page shows, never an address.
type MapNode struct {
	ID        string   `json:"id"`
	Name      string   `json:"name"`
	Namespace string   `json:"namespace,omitempty"`
	Kind      string   `json:"kind"` // service, database, cache, queue, external, private, kubernetes, local
	System    string   `json:"system"`
	RPS       *float64 `json:"rps"`
	ErrorPct  *float64 `json:"error_pct"`
	P95Ms     *float64 `json:"p95_ms"`
	// Health is ok, warn, critical or unknown; only services are judged.
	Health string `json:"health"`
}

// MapEdge is one caller → callee pair.
type MapEdge struct {
	Source   string   `json:"source"`
	Target   string   `json:"target"`
	Kind     string   `json:"kind"`
	RPS      *float64 `json:"rps"`
	ErrorPct *float64 `json:"error_pct"`
	P95Ms    *float64 `json:"p95_ms"`
	// Via is "public-address" when the calls left through a public address
	// and came back in to this service (hairpin.go).
	Via string `json:"via,omitempty"`
}

// ServiceMap is every edge that starts or ends in the workspace.
type ServiceMap struct {
	Workspace   Workspace `json:"workspace"`
	Range       string    `json:"range"`
	GeneratedAt time.Time `json:"generated_at"`
	Nodes       []MapNode `json:"nodes"`
	Edges       []MapEdge `json:"edges"`
}

// Health thresholds of the service map: an error share or a p95 at or above
// these colours a service.
const (
	mapWarnErrorPct     = 1.0
	mapCriticalErrorPct = 5.0
	mapWarnP95Ms        = 500.0
	mapCriticalP95Ms    = 2000.0
)

// nodeHealth judges a service by its error share and p95; any other kind of
// node, and a service with no numbers, is unknown.
func nodeHealth(kind string, errorPct, p95Ms *float64) string {
	if kind != PeerService || (errorPct == nil && p95Ms == nil) {
		return "unknown"
	}
	e, p := 0.0, 0.0
	if errorPct != nil {
		e = *errorPct
	}
	if p95Ms != nil {
		p = *p95Ms
	}
	switch {
	case e >= mapCriticalErrorPct || p >= mapCriticalP95Ms:
		return "critical"
	case e >= mapWarnErrorPct || p >= mapWarnP95Ms:
		return "warn"
	}
	return "ok"
}

// edgeSelectors are both ends of an edge that may belong to the workspace: a
// call into a database has no server-side workspace labels, a call from a
// browser has no client-side ones.
func edgeSelectors(w Workspace, extra string) [2]string {
	return [2]string{
		fmt.Sprintf(`{client_k8s_cluster_name=%s,client_artemis_project=%s%s}`, quote(w.Cluster), quote(w.Project), extra),
		fmt.Sprintf(`{server_k8s_cluster_name=%s,server_artemis_project=%s%s}`, quote(w.Cluster), quote(w.Project), extra),
	}
}

func edgeRate(w Workspace, window time.Duration, failedOnly bool) string {
	sel := edgeSelectors(w, failedSelector(failedOnly))
	by := "client, server, connection_type"
	return fmt.Sprintf("(sum by (%s) (%s)) or (sum by (%s) (%s))",
		by, rateExpr(graphRequests, sel[0], window), by, rateExpr(graphRequests, sel[1], window))
}

func edgeLatency(w Workspace, window time.Duration) string {
	sel := edgeSelectors(w, "")
	metric := "traces_service_graph_request_server_seconds_bucket"
	q := func(s string) string {
		return fmt.Sprintf("histogram_quantile(0.95, sum by (client, server, le) (%s))", rateExpr(metric, s, window))
	}
	return fmt.Sprintf("(%s) or (%s)", q(sel[0]), q(sel[1]))
}

func edgeKey(labels map[string]string) string { return labels["client"] + "\x00" + labels["server"] }

// ServiceMap is read through shared (shared.go): served at once while fresh or
// stale, read once per key, kept warm while people look at it.
func (s *Service) ServiceMap(ctx context.Context, w Workspace, r Range) (*ServiceMap, error) {
	key := "map|" + w.Key() + "|" + r.Key
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.serviceMapRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*ServiceMap), nil
}

func (s *Service) serviceMapRead(ctx context.Context, w Workspace, r Range) (*ServiceMap, error) {
	overview, err := s.Overview(ctx, w, r)
	if err != nil {
		return nil, err
	}
	current := 5 * time.Minute
	b := s.newBatch(ctx, r)
	b.instant("edges", edgeRate(w, r.Window, false))
	b.instant("edges_now", edgeRate(w, current, false))
	b.instant("failed", edgeRate(w, current, true))
	b.instant("p95", edgeLatency(w, current))
	if err := b.wait(); err != nil {
		return nil, err
	}
	failed, latency := map[string]float64{}, map[string]float64{}
	for _, sample := range b.samples["failed"] {
		failed[edgeKey(sample.Labels)] += sample.Value
	}
	for _, sample := range b.samples["p95"] {
		latency[edgeKey(sample.Labels)] = sample.Value
	}
	now := map[string]float64{}
	for _, sample := range b.samples["edges_now"] {
		now[edgeKey(sample.Labels)] += sample.Value
	}
	services := map[string]ServiceRow{}
	for _, row := range overview.Services {
		services[row.Name] = row
	}
	table, _ := s.peerResolver(ctx, w, r)
	names := []string{}
	hints := map[string]string{}
	for _, sample := range b.samples["edges"] {
		names = append(names, sample.Labels["client"], sample.Labels["server"])
		hints[sample.Labels["server"]] = dependencyKind(sample.Labels["connection_type"])
	}
	peers := table.resolveAll(names, knownServices(overview), hints)
	out := &ServiceMap{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), Nodes: []MapNode{}, Edges: []MapEdge{}}
	nodes := map[string]*MapNode{}
	node := func(peer Peer) {
		if nodes[peer.ID] != nil {
			return
		}
		n := &MapNode{ID: peer.ID, Name: peer.Name, Kind: peer.Kind, System: peer.System}
		if row, ok := services[peer.ID]; ok {
			n.Kind, n.Namespace, n.RPS, n.ErrorPct, n.P95Ms = PeerService, row.Namespace, row.RPS, row.ErrorPct, row.P95Ms
		}
		nodes[peer.ID] = n
	}
	type edgeSum struct {
		rps, failed float64
		p95         *float64
	}
	sums := map[string]*edgeSum{}
	edgeOf := map[string]*MapEdge{}
	order := []string{}
	seen := map[string]bool{}
	// Edges active anywhere in the range are drawn; their numbers are the last
	// five minutes', so a quiet edge shows as 0 rather than disappearing.
	for _, sample := range b.samples["edges"] {
		client, server := sample.Labels["client"], sample.Labels["server"]
		k := edgeKey(sample.Labels)
		if client == "" || server == "" || seen[k] {
			continue
		}
		seen[k] = true
		from, to := peers[client], peers[server]
		via := ""
		if to.Kind != PeerService {
			if hp, ok := table.hairpin(client, server); ok {
				to, via = hp, viaOf(server)
			}
		}
		if from.ID == to.ID {
			continue
		}
		node(from)
		node(to)
		ek := from.ID + "\x00" + to.ID
		edge := edgeOf[ek]
		if edge == nil {
			edge = &MapEdge{Source: from.ID, Target: to.ID, Kind: to.Kind}
			edgeOf[ek] = edge
			sums[ek] = &edgeSum{}
			order = append(order, ek)
		}
		if via != "" {
			edge.Via = via
		}
		sum := sums[ek]
		sum.rps += now[k]
		sum.failed += failed[k]
		if v, ok := latency[k]; ok {
			if ms := scaled(number(v), 1000); ms != nil && (sum.p95 == nil || *ms > *sum.p95) {
				sum.p95 = ms
			}
		}
	}
	// Numbers into each node from the edges that end there, for the nodes
	// that report none of their own (a database, the internet).
	into := map[string]*edgeSum{}
	for _, ek := range order {
		edge, sum := edgeOf[ek], sums[ek]
		edge.RPS = number(sum.rps)
		if sum.rps > 0 {
			edge.ErrorPct = number(100 * sum.failed / sum.rps)
		}
		edge.P95Ms = sum.p95
		out.Edges = append(out.Edges, *edge)
		in := into[edge.Target]
		if in == nil {
			in = &edgeSum{}
			into[edge.Target] = in
		}
		in.rps += sum.rps
		in.failed += sum.failed
		if sum.p95 != nil && (in.p95 == nil || *sum.p95 > *in.p95) {
			in.p95 = sum.p95
		}
	}
	for _, row := range overview.Services {
		node(Peer{ID: row.Name, Name: row.Name, Kind: PeerService})
	}
	for id, n := range nodes {
		if in := into[id]; in != nil && n.RPS == nil {
			n.RPS = number(in.rps)
			if in.rps > 0 {
				n.ErrorPct = number(100 * in.failed / in.rps)
			}
			n.P95Ms = in.p95
		}
		n.Health = nodeHealth(n.Kind, n.ErrorPct, n.P95Ms)
		out.Nodes = append(out.Nodes, *n)
	}
	sort.Slice(out.Nodes, func(i, j int) bool { return out.Nodes[i].ID < out.Nodes[j].ID })
	sort.Slice(out.Edges, func(i, j int) bool {
		return out.Edges[i].Source+"\x00"+out.Edges[i].Target < out.Edges[j].Source+"\x00"+out.Edges[j].Target
	})
	return out, nil
}

// --- Synthetics ---

// ProbeRow is one synthetic check.
type ProbeRow struct {
	Name          string   `json:"name"`
	Module        string   `json:"module"`
	Target        string   `json:"target"`
	Up            *bool    `json:"up"`
	UptimePct     *float64 `json:"uptime_pct"`
	DurationMs    *float64 `json:"duration_ms"`
	HTTPStatus    *float64 `json:"http_status"`
	CertExpiresIn *float64 `json:"cert_expires_in_days"`
	// Source is who runs the check: "agent" (the agent's own probes),
	// "gatus" (the managed Gatus) or "external" (a team's Gatus, SourceName).
	Source     string `json:"source"`
	SourceName string `json:"source_name,omitempty"`
	Group      string `json:"group,omitempty"`
	// Locations is each site's state ("down from PDC only" vs "down
	// everywhere"); Up is true only when every site is up.
	Locations []ProbeLocation `json:"locations"`
	Failing   []ProbeFailure  `json:"failing"`
	// Conditions and Import: an external check's rules, and the managed check
	// it would become on Import (when its rules fit one).
	Conditions []string        `json:"conditions,omitempty"`
	Import     *SyntheticCheck `json:"import,omitempty"`
	// History is an external check's last results, oldest first: a
	// connected Gatus is read over its API, so it has no series in the range.
	History []ProbeResult `json:"history,omitempty"`
}

// ProbeResult is one run of a check: when, whether it passed, how long it took.
type ProbeResult struct {
	At         time.Time `json:"at"`
	OK         bool      `json:"ok"`
	DurationMs float64   `json:"duration_ms"`
}

// ProbeLocation is a check's state from one site.
type ProbeLocation struct {
	Location   string   `json:"location"`
	Up         bool     `json:"up"`
	DurationMs *float64 `json:"duration_ms"`
}

// Synthetics is the synthetics page.
type Synthetics struct {
	Workspace   Workspace     `json:"workspace"`
	Range       string        `json:"range"`
	GeneratedAt time.Time     `json:"generated_at"`
	Probes      []ProbeRow    `json:"probes"`
	Duration    []NamedSeries `json:"duration"`
	Success     []NamedSeries `json:"success"`
	// Problems are the check sources that could not be read just now.
	Problems []string `json:"problems"`
}

func probeKey(labels map[string]string) string { return labels["probe"] }

func gatusDown(samples []Sample) bool {
	for _, sample := range samples {
		if sample.Labels["source"] == "gatus" && sample.Value < 1 {
			return true
		}
	}
	return false
}

// topCodes is, per probe, the HTTP code answered most often.
func topCodes(samples []Sample) map[string]float64 {
	best := map[string]float64{}
	out := map[string]float64{}
	for _, sample := range samples {
		probe := sample.Labels["probe"]
		code, err := strconv.ParseFloat(sample.Labels["code"], 64)
		if err != nil || sample.Value <= 0 || sample.Value <= best[probe] {
			continue
		}
		best[probe] = sample.Value
		out[probe] = code
	}
	return out
}

// Synthetics is read through shared (shared.go).
func (s *Service) Synthetics(ctx context.Context, w Workspace, r Range) (*Synthetics, error) {
	key := "synthetics|" + w.Key() + "|" + r.Key
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.syntheticsRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*Synthetics), nil
}

func (s *Service) syntheticsRead(ctx context.Context, w Workspace, r Range) (*Synthetics, error) {
	sel := integrationSelector(w)
	by := "probe, probe_module, probe_target, source"
	b := s.newBatch(ctx, r)
	// Up only when every site is up: min over the sites.
	b.instant("up", fmt.Sprintf("min by (%s) (probe_success%s)", by, sel))
	b.instant("sites", fmt.Sprintf("max by (probe, location) (probe_success%s)", integrationSelector(w, `location!=""`)))
	b.instant("site_duration", fmt.Sprintf("max by (probe, location) (probe_duration_seconds%s)", integrationSelector(w, `location!=""`)))
	b.instant("uptime", fmt.Sprintf("100 * avg by (probe) (avg_over_time(probe_success%s[%s]))", sel, promDuration(r.Duration)))
	b.instant("duration", fmt.Sprintf("max by (probe) (probe_duration_seconds%s)", sel))
	b.instant("status", fmt.Sprintf("max by (probe) (probe_http_status_code%s)", sel))
	// Gatus counts responses by code: the code answered most in 10 minutes.
	b.instant("codes", fmt.Sprintf("sum by (probe, code) (increase(probe_http_responses_total%s[10m]))", sel))
	// The agent reports the expiry time, Gatus the seconds left.
	b.instant("cert", fmt.Sprintf("min by (probe) (((probe_ssl_earliest_cert_expiry%s - time()) or probe_ssl_cert_expires_in_seconds%s) / 86400)", sel, sel))
	b.rangeQuery("duration", fmt.Sprintf("max by (probe) (probe_duration_seconds%s)", sel))
	b.rangeQuery("success", fmt.Sprintf("100 * avg by (probe) (avg_over_time(probe_success%s[%s]))", sel, promDuration(r.Step)))
	if err := b.wait(); err != nil {
		return nil, err
	}
	uptime, duration := byLabel(b.samples["uptime"], "probe"), byLabel(b.samples["duration"], "probe")
	status, cert := byLabel(b.samples["status"], "probe"), byLabel(b.samples["cert"], "probe")
	for probe, code := range topCodes(b.samples["codes"]) {
		if _, ok := status[probe]; !ok {
			status[probe] = code
		}
	}
	sites := map[string][]ProbeLocation{}
	siteDuration := map[string]float64{}
	for _, sample := range b.samples["site_duration"] {
		siteDuration[sample.Labels["probe"]+"\x00"+sample.Labels["location"]] = sample.Value
	}
	for _, sample := range b.samples["sites"] {
		probe, location := sample.Labels["probe"], sample.Labels["location"]
		site := ProbeLocation{Location: location, Up: sample.Value >= 1}
		if v, ok := siteDuration[probe+"\x00"+location]; ok {
			site.DurationMs = scaled(&v, 1000)
		}
		sites[probe] = append(sites[probe], site)
	}
	var failures map[string][]ProbeFailure
	out := &Synthetics{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), Probes: []ProbeRow{}, Problems: []string{}}
	// Why a managed check fails is only read when one is down.
	if s.gatus != nil && gatusDown(b.samples["up"]) {
		failures = s.gatus.managedFailures(ctx, w)
	}
	for _, sample := range b.samples["up"] {
		name := probeKey(sample.Labels)
		up := sample.Value >= 1
		row := ProbeRow{Name: name, Module: sample.Labels["probe_module"], Target: sample.Labels["probe_target"], Up: &up,
			UptimePct: lookup(uptime, name), DurationMs: scaled(lookup(duration, name), 1000), CertExpiresIn: lookup(cert, name),
			Source: sample.Labels["source"], Locations: sites[name], Failing: failures[name]}
		if row.Source == "" {
			row.Source = "agent"
		}
		if row.Source == "gatus" {
			row.Group = gatusGroup(w)
		}
		if row.Locations == nil {
			row.Locations = []ProbeLocation{}
		}
		sort.Slice(row.Locations, func(i, j int) bool { return row.Locations[i].Location < row.Locations[j].Location })
		if row.Failing == nil {
			row.Failing = []ProbeFailure{}
		}
		if v := lookup(status, name); v != nil && *v > 0 {
			row.HTTPStatus = v
		}
		out.Probes = append(out.Probes, row)
	}
	if s.gatus != nil {
		external, problems := s.gatus.externalRows(ctx, w)
		for _, row := range external {
			row.Locations = []ProbeLocation{}
			if row.Failing == nil {
				row.Failing = []ProbeFailure{}
			}
			out.Probes = append(out.Probes, row)
		}
		out.Problems = append(out.Problems, problems...)
	}
	sort.SliceStable(out.Probes, func(i, j int) bool {
		if out.Probes[i].Name != out.Probes[j].Name {
			return out.Probes[i].Name < out.Probes[j].Name
		}
		return out.Probes[i].Source < out.Probes[j].Source
	})
	out.Duration = named(b.series["duration"], "probe", 1000)
	out.Success = named(b.series["success"], "probe", 1)
	return out, nil
}

// --- Databases ---

// PostgresInstance is one monitored PostgreSQL server, or a MySQL one in
// Databases.MySQL (TPS and Deadlocks are then empty: MySQL's load is its
// queries per second).
type PostgresInstance struct {
	Instance       string   `json:"instance"`
	Namespace      string   `json:"namespace"`
	System         string   `json:"system"`
	Up             bool     `json:"up"`
	Connections    *float64 `json:"connections"`
	MaxConnections *float64 `json:"max_connections"`
	TPS            *float64 `json:"tps"`
	CacheHitPct    *float64 `json:"cache_hit_pct"`
	Locks          *float64 `json:"locks"`
	Deadlocks      *float64 `json:"deadlocks"`
	LongestTxSec   *float64 `json:"longest_tx_seconds"`
	// Blocked is how many sessions wait on a lock now.
	Blocked *float64 `json:"blocked"`
	// QueriesPerSec and AvgLatencyMs come from pg_stat_statements (the
	// monitoring role left out), for Datadog DBM's database list.
	QueriesPerSec *float64 `json:"queries_per_sec"`
	AvgLatencyMs  *float64 `json:"avg_latency_ms"`
}

// PostgresDatabase is one database on an instance.
type PostgresDatabase struct {
	Instance    string   `json:"instance"`
	Name        string   `json:"name"`
	SizeBytes   *float64 `json:"size_bytes"`
	TPS         *float64 `json:"tps"`
	RollbackPct *float64 `json:"rollback_pct"`
}

// StatementRow is one normalized statement from pg_stat_statements. The text
// is not a metric: it comes from the query associations the database agent
// logs, with literals already redacted, and is empty when none was logged.
type StatementRow struct {
	Instance    string   `json:"instance"`
	Database    string   `json:"database"`
	QueryID     string   `json:"query_id"`
	Text        string   `json:"text"`
	CallsPerSec *float64 `json:"calls_per_sec"`
	MeanMs      *float64 `json:"mean_ms"`
	TimeShare   *float64 `json:"time_share_pct"`
	RowsPerCall *float64 `json:"rows_per_call"`
}

// RedisInstance is one monitored Redis.
type RedisInstance struct {
	Instance    string   `json:"instance"`
	Namespace   string   `json:"namespace"`
	Up          bool     `json:"up"`
	OpsPerSec   *float64 `json:"ops_per_sec"`
	HitPct      *float64 `json:"hit_pct"`
	MemoryBytes *float64 `json:"memory_bytes"`
	MaxMemory   *float64 `json:"max_memory_bytes"`
	Clients     *float64 `json:"clients"`
	EvictedPS   *float64 `json:"evicted_per_sec"`
}

// Databases is the database monitoring page.
type Databases struct {
	Workspace   Workspace          `json:"workspace"`
	Range       string             `json:"range"`
	GeneratedAt time.Time          `json:"generated_at"`
	Postgres    []PostgresInstance `json:"postgres"`
	MySQL       []PostgresInstance `json:"mysql"`
	MSSQL       []PostgresInstance `json:"mssql"`
	PGDatabases []PostgresDatabase `json:"pg_databases"`
	Statements  []StatementRow     `json:"statements"`
	Redis       []RedisInstance    `json:"redis"`
	PGTPS       []NamedSeries      `json:"pg_tps"`
	RedisOps    []NamedSeries      `json:"redis_ops"`
	// MySQLQPS is each MySQL instance's statements per second.
	MySQLQPS []NamedSeries `json:"mysql_qps"`
	// MSSQLBatches is each SQL Server instance's batch requests per second.
	MSSQLBatches []NamedSeries `json:"mssql_batches"`
}

// maxStatements is the top-N by total time.
const maxStatements = 25

// systemDatabases are left out of the per-database list.
const systemDatabases = `datname!~"template0|template1"`

// pgSessionTotals keeps pg_stat_activity_count's per database and state totals. The Artemis Sensor
// also sends the same sessions broken down by user, application and wait (with backend_type), so
// a sum over every series counts each session twice; postgres_exporter sends the totals only.
const pgSessionTotals = `backend_type=""`

// Databases is read through shared (shared.go).
func (s *Service) Databases(ctx context.Context, w Workspace, r Range) (*Databases, error) {
	key := "databases|" + w.Key() + "|" + r.Key
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.databasesRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*Databases), nil
}

func (s *Service) databasesRead(ctx context.Context, w Workspace, r Range) (*Databases, error) {
	current := 5 * time.Minute
	sel := integrationSelector(w)
	pg := "db_instance, namespace"
	rateBy := func(by, metric, selector string, window time.Duration) string {
		return fmt.Sprintf("sum by (%s) (%s)", by, rateExpr(metric, selector, window))
	}
	tps := func(by string, window time.Duration) string {
		return fmt.Sprintf("(%s + %s)", rateBy(by, "pg_stat_database_xact_commit", sel, window), rateBy(by, "pg_stat_database_xact_rollback", sel, window))
	}
	dbSel := integrationSelector(w, systemDatabases)
	stmt := "db_instance, datname, queryid"
	// The monitoring role's own queries (Artemis's integration connects as
	// artemis_monitor) are not the application's workload.
	app := []string{`user!="artemis_monitor"`}
	stSum := func(by, metric string, window time.Duration) string {
		return statementSum(by, metric, w, window, app, "")
	}
	b := s.newBatch(ctx, r)
	b.instant("pg_up", fmt.Sprintf("max by (%s) (pg_up%s)", pg, sel))
	b.instant("pg_conn", fmt.Sprintf("sum by (%s) (pg_stat_activity_count%s)", pg, integrationSelector(w, pgSessionTotals)))
	b.instant("pg_max_conn", fmt.Sprintf("max by (%s) (pg_settings_max_connections%s)", pg, sel))
	b.instant("pg_tps", tps(pg, current))
	b.instant("pg_hit", fmt.Sprintf("100 * %s / (%s + %s)", rateBy(pg, "pg_stat_database_blks_hit", sel, current),
		rateBy(pg, "pg_stat_database_blks_hit", sel, current), rateBy(pg, "pg_stat_database_blks_read", sel, current)))
	b.instant("pg_locks", fmt.Sprintf("sum by (%s) (pg_locks_count%s)", pg, sel))
	b.instant("pg_deadlocks", fmt.Sprintf("sum by (%s) (%s)", pg, agentCounterIncrease("pg_stat_database_deadlocks"+sel, r.Duration)))
	b.instant("pg_longest_tx", fmt.Sprintf("max by (%s) (pg_stat_activity_max_tx_duration%s)", pg, sel))
	b.instant("pg_blocked", fmt.Sprintf("sum by (%s) (pg_stat_activity_count%s)", pg, integrationSelector(w, `wait_event_type="Lock"`)))
	b.instant("db_size", fmt.Sprintf("max by (db_instance, datname) (pg_database_size_bytes%s)", dbSel))
	b.instant("db_tps", fmt.Sprintf("(%s + %s)", rateBy("db_instance, datname", "pg_stat_database_xact_commit", dbSel, current),
		rateBy("db_instance, datname", "pg_stat_database_xact_rollback", dbSel, current)))
	b.instant("db_rollback", fmt.Sprintf("100 * %s / (%s + %s)", rateBy("db_instance, datname", "pg_stat_database_xact_rollback", dbSel, current),
		rateBy("db_instance, datname", "pg_stat_database_xact_commit", dbSel, current), rateBy("db_instance, datname", "pg_stat_database_xact_rollback", dbSel, current)))
	b.instant("st_time", fmt.Sprintf("topk(%d, %s > 0)", maxStatements, stSum(stmt, "pg_stat_statements_seconds_total", r.Window)))
	b.instant("st_time_total", stSum("db_instance", "pg_stat_statements_seconds_total", r.Window))
	b.instant("st_calls", stSum(stmt, "pg_stat_statements_calls_total", r.Window))
	// Queries/s and average latency over every statement: agent 0.18.13+ sends
	// running totals of all of pg_stat_statements; older agents only the ranked
	// statements (50 per database), which undercounts a busy server.
	allOr := func(all, ranked string) string {
		return fmt.Sprintf("(%s or %s)", stSum("db_instance", all, current), stSum("db_instance", ranked, current))
	}
	b.instant("st_calls_total", allOr("pg_stat_statements_all_calls_total", "pg_stat_statements_calls_total"))
	b.instant("st_time_current", allOr("pg_stat_statements_all_seconds_total", "pg_stat_statements_seconds_total"))
	b.instant("st_rows", stSum(stmt, "pg_stat_statements_rows_total", r.Window))
	// MySQL: sessions, buffer pool hits, row locks, transactions, schemas.
	b.instant("my_up", fmt.Sprintf("max by (%s) (mysql_up%s)", pg, sel))
	b.instant("my_conn", fmt.Sprintf("max by (%s) (mysql_global_status_threads_connected%s)", pg, sel))
	b.instant("my_max_conn", fmt.Sprintf("max by (%s) (mysql_global_variables_max_connections%s)", pg, sel))
	b.instant("my_hit", fmt.Sprintf("100 * (1 - %s / (%s > 0))", rateBy(pg, "mysql_global_status_innodb_buffer_pool_reads", sel, current),
		rateBy(pg, "mysql_global_status_innodb_buffer_pool_read_requests", sel, current)))
	b.instant("my_locks", fmt.Sprintf("max by (%s) (mysql_global_status_innodb_row_lock_current_waits%s)", pg, sel))
	b.instant("my_longest_tx", fmt.Sprintf("max by (%s) (mysql_innodb_trx_max_seconds%s)", pg, sel))
	b.instant("my_blocked", fmt.Sprintf("max by (%s) (mysql_innodb_trx_lock_wait%s)", pg, sel))
	b.instant("my_schema_size", fmt.Sprintf(`sum by (db_instance, schema) (mysql_info_schema_table_size%s)`, integrationSelector(w, `component!="data_free"`)))
	b.rangeQuery("my_qps", rateBy("db_instance", "mysql_global_status_questions", sel, r.Window))
	// SQL Server: sessions, transactions, buffer cache, blocked processes, deadlocks.
	b.instant("ms_up", fmt.Sprintf("max by (%s) (mssql_up%s)", pg, sel))
	b.instant("ms_conn", fmt.Sprintf("max by (%s) (mssql_user_connections%s)", pg, sel))
	b.instant("ms_max_conn", fmt.Sprintf("max by (%s) (mssql_max_connections%s)", pg, sel))
	b.instant("ms_tps", rateBy(pg, "mssql_transactions_total", sel, current))
	b.instant("ms_hit", fmt.Sprintf("max by (%s) (mssql_buffer_cache_hit_ratio%s)", pg, sel))
	b.instant("ms_blocked", fmt.Sprintf("max by (%s) (mssql_processes_blocked%s)", pg, sel))
	b.instant("ms_deadlocks", fmt.Sprintf("sum by (%s) (%s)", pg, agentCounterIncrease("mssql_deadlocks_total"+sel, r.Duration)))
	b.instant("ms_longest_tx", fmt.Sprintf("max by (%s) (mssql_sessions_max_tx_seconds%s)", pg, sel))
	b.instant("ms_db_size", fmt.Sprintf("max by (db_instance, database) (mssql_database_size_bytes%s)", sel))
	b.rangeQuery("ms_batches", rateBy("db_instance", "mssql_batch_requests_total", sel, r.Window))
	rd := "db_instance, namespace"
	b.instant("redis_up", fmt.Sprintf("max by (%s) (redis_up%s)", rd, sel))
	b.instant("redis_ops", rateBy(rd, "redis_commands_processed_total", sel, current))
	b.instant("redis_hit", fmt.Sprintf("100 * %s / (%s + %s)", rateBy(rd, "redis_keyspace_hits_total", sel, current),
		rateBy(rd, "redis_keyspace_hits_total", sel, current), rateBy(rd, "redis_keyspace_misses_total", sel, current)))
	b.instant("redis_mem", fmt.Sprintf("max by (%s) (redis_memory_used_bytes%s)", rd, sel))
	b.instant("redis_max_mem", fmt.Sprintf("max by (%s) (redis_memory_max_bytes%s)", rd, sel))
	b.instant("redis_clients", fmt.Sprintf("max by (%s) (redis_connected_clients%s)", rd, sel))
	b.instant("redis_evicted", rateBy(rd, "redis_evicted_keys_total", sel, current))
	b.rangeQuery("pg_tps", tps("db_instance", r.Window))
	b.rangeQuery("redis_ops", rateBy("db_instance", "redis_commands_processed_total", sel, r.Window))
	if err := b.wait(); err != nil {
		return nil, err
	}
	inst := func(name string) map[string]float64 { return byLabel(b.samples[name], "db_instance") }
	out := &Databases{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), MySQL: []PostgresInstance{}, MSSQL: []PostgresInstance{},
		Postgres: []PostgresInstance{}, PGDatabases: []PostgresDatabase{}, Statements: []StatementRow{}, Redis: []RedisInstance{}}

	conn, maxConn, pgTPS, hit, locks, deadlocks, longest, blocked := inst("pg_conn"), inst("pg_max_conn"), inst("pg_tps"), inst("pg_hit"), inst("pg_locks"), inst("pg_deadlocks"), inst("pg_longest_tx"), inst("pg_blocked")
	qps, busy := inst("st_calls_total"), inst("st_time_current")
	for _, sample := range b.samples["pg_up"] {
		name := sample.Labels["db_instance"]
		out.Postgres = append(out.Postgres, PostgresInstance{Instance: name, Namespace: sample.Labels["namespace"], System: "postgresql", Up: sample.Value >= 1,
			Connections: lookup(conn, name), MaxConnections: lookup(maxConn, name), TPS: lookup(pgTPS, name), CacheHitPct: lookup(hit, name),
			Locks: lookup(locks, name), Deadlocks: lookup(deadlocks, name), LongestTxSec: lookup(longest, name), QueriesPerSec: lookup(qps, name),
			Blocked: lookup(blocked, name)})
		if calls := qps[name]; calls > 0 {
			out.Postgres[len(out.Postgres)-1].AvgLatencyMs = number(1000 * busy[name] / calls)
		}
	}
	sort.Slice(out.Postgres, func(i, j int) bool { return out.Postgres[i].Instance < out.Postgres[j].Instance })
	myConn, myMax, myHit, myLocks, myLongest, myBlocked := inst("my_conn"), inst("my_max_conn"), inst("my_hit"), inst("my_locks"), inst("my_longest_tx"), inst("my_blocked")
	for _, sample := range b.samples["my_up"] {
		name := sample.Labels["db_instance"]
		row := PostgresInstance{Instance: name, Namespace: sample.Labels["namespace"], System: "mysql", Up: sample.Value >= 1,
			Connections: lookup(myConn, name), MaxConnections: lookup(myMax, name), CacheHitPct: lookup(myHit, name), Locks: lookup(myLocks, name),
			LongestTxSec: lookup(myLongest, name), Blocked: lookup(myBlocked, name), QueriesPerSec: lookup(qps, name)}
		if calls := qps[name]; calls > 0 {
			row.AvgLatencyMs = number(1000 * busy[name] / calls)
		}
		out.MySQL = append(out.MySQL, row)
	}
	sort.Slice(out.MySQL, func(i, j int) bool { return out.MySQL[i].Instance < out.MySQL[j].Instance })
	msConn, msMax, msTPS, msHit, msBlocked, msDeadlocks, msLongest := inst("ms_conn"), inst("ms_max_conn"), inst("ms_tps"), inst("ms_hit"), inst("ms_blocked"), inst("ms_deadlocks"), inst("ms_longest_tx")
	for _, sample := range b.samples["ms_up"] {
		name := sample.Labels["db_instance"]
		row := PostgresInstance{Instance: name, Namespace: sample.Labels["namespace"], System: "mssql", Up: sample.Value >= 1,
			Connections: lookup(msConn, name), MaxConnections: lookup(msMax, name), TPS: lookup(msTPS, name), CacheHitPct: lookup(msHit, name),
			Blocked: lookup(msBlocked, name), Locks: lookup(msBlocked, name), Deadlocks: lookup(msDeadlocks, name), LongestTxSec: lookup(msLongest, name),
			QueriesPerSec: lookup(qps, name)}
		if calls := qps[name]; calls > 0 {
			row.AvgLatencyMs = number(1000 * busy[name] / calls)
		}
		out.MSSQL = append(out.MSSQL, row)
	}
	sort.Slice(out.MSSQL, func(i, j int) bool { return out.MSSQL[i].Instance < out.MSSQL[j].Instance })

	dbKey := func(labels map[string]string) string { return labels["db_instance"] + "/" + labels["datname"] }
	index := func(name string, key func(map[string]string) string) map[string]float64 {
		m := map[string]float64{}
		for _, sample := range b.samples[name] {
			m[key(sample.Labels)] = sample.Value
		}
		return m
	}
	dbTPS, dbRollback := index("db_tps", dbKey), index("db_rollback", dbKey)
	for _, sample := range b.samples["db_size"] {
		k := dbKey(sample.Labels)
		out.PGDatabases = append(out.PGDatabases, PostgresDatabase{Instance: sample.Labels["db_instance"], Name: sample.Labels["datname"],
			SizeBytes: number(sample.Value), TPS: lookup(dbTPS, k), RollbackPct: lookup(dbRollback, k)})
	}
	for _, sample := range b.samples["my_schema_size"] {
		out.PGDatabases = append(out.PGDatabases, PostgresDatabase{Instance: sample.Labels["db_instance"], Name: sample.Labels["schema"], SizeBytes: number(sample.Value)})
	}
	for _, sample := range b.samples["ms_db_size"] {
		out.PGDatabases = append(out.PGDatabases, PostgresDatabase{Instance: sample.Labels["db_instance"], Name: sample.Labels["database"], SizeBytes: number(sample.Value)})
	}
	sort.Slice(out.PGDatabases, func(i, j int) bool {
		return out.PGDatabases[i].Instance+"/"+out.PGDatabases[i].Name < out.PGDatabases[j].Instance+"/"+out.PGDatabases[j].Name
	})

	stKey := func(labels map[string]string) string {
		return labels["db_instance"] + "/" + labels["datname"] + "/" + labels["queryid"]
	}
	calls, rows, totals := index("st_calls", stKey), index("st_rows", stKey), inst("st_time_total")
	for _, sample := range b.samples["st_time"] {
		k := stKey(sample.Labels)
		row := StatementRow{Instance: sample.Labels["db_instance"], Database: sample.Labels["datname"], QueryID: sample.Labels["queryid"],
			CallsPerSec: lookup(calls, k)}
		if c := calls[k]; c > 0 {
			row.MeanMs = number(1000 * sample.Value / c)
			row.RowsPerCall = number(rows[k] / c)
		}
		if total := totals[sample.Labels["db_instance"]]; total > 0 {
			row.TimeShare = number(100 * sample.Value / total)
		}
		out.Statements = append(out.Statements, row)
	}
	sort.Slice(out.Statements, func(i, j int) bool {
		a, b := out.Statements[i].TimeShare, out.Statements[j].TimeShare
		if a == nil || b == nil {
			return b == nil && a != nil
		}
		return *a > *b
	})

	ids := make([]string, 0, len(out.Statements))
	for _, st := range out.Statements {
		ids = append(ids, st.QueryID)
	}
	texts := s.statementTexts(ctx, w, ids)
	for i := range out.Statements {
		out.Statements[i].Text = texts[out.Statements[i].QueryID]
	}

	ops, rhit, mem, maxMem, clients, evicted := inst("redis_ops"), inst("redis_hit"), inst("redis_mem"), inst("redis_max_mem"), inst("redis_clients"), inst("redis_evicted")
	for _, sample := range b.samples["redis_up"] {
		name := sample.Labels["db_instance"]
		row := RedisInstance{Instance: name, Namespace: sample.Labels["namespace"], Up: sample.Value >= 1, OpsPerSec: lookup(ops, name),
			HitPct: lookup(rhit, name), MemoryBytes: lookup(mem, name), Clients: lookup(clients, name), EvictedPS: lookup(evicted, name)}
		// maxmemory 0 means unlimited.
		if v := lookup(maxMem, name); v != nil && *v > 0 {
			row.MaxMemory = v
		}
		out.Redis = append(out.Redis, row)
	}
	sort.Slice(out.Redis, func(i, j int) bool { return out.Redis[i].Instance < out.Redis[j].Instance })
	out.PGTPS = named(b.series["pg_tps"], "db_instance", 1)
	out.RedisOps = named(b.series["redis_ops"], "db_instance", 1)
	out.MySQLQPS = named(b.series["my_qps"], "db_instance", 1)
	out.MSSQLBatches = named(b.series["ms_batches"], "db_instance", 1)
	return out, nil
}

// --- Queues ---

// RabbitQueue is one RabbitMQ queue.
type RabbitQueue struct {
	Instance     string   `json:"instance"`
	VHost        string   `json:"vhost"`
	Queue        string   `json:"queue"`
	Ready        *float64 `json:"ready"`
	Unacked      *float64 `json:"unacked"`
	Consumers    *float64 `json:"consumers"`
	PublishPS    *float64 `json:"publish_per_sec"`
	DeliverPS    *float64 `json:"deliver_per_sec"`
	RedeliverPS  *float64 `json:"redeliver_per_sec"`
	OldestAgeSec *float64 `json:"oldest_age_seconds"`
}

// KafkaGroup is one consumer group on one topic.
type KafkaGroup struct {
	Instance  string   `json:"instance"`
	Group     string   `json:"group"`
	Topic     string   `json:"topic"`
	Lag       *float64 `json:"lag"`
	Members   *float64 `json:"members"`
	ProducePS *float64 `json:"produce_per_sec"`
	ConsumePS *float64 `json:"consume_per_sec"`
}

// Queues is the message queue page.
type Queues struct {
	Workspace   Workspace     `json:"workspace"`
	Range       string        `json:"range"`
	GeneratedAt time.Time     `json:"generated_at"`
	RabbitMQ    []RabbitQueue `json:"rabbitmq"`
	Kafka       []KafkaGroup  `json:"kafka"`
	Backlog     []NamedSeries `json:"backlog"`
	Lag         []NamedSeries `json:"lag"`
}

func (s *Service) Queues(ctx context.Context, w Workspace, r Range) (*Queues, error) {
	key := "queues|" + w.Key() + "|" + r.Key
	// Shared, not kept warm (shared.go): a 5 s cache made each beat of the
	// page a cold 2-17 s read on DemoShop (2026-12-10).
	value, err := s.shared(withoutWarming(ctx), key, r, func(ctx context.Context) (any, error) { return s.queuesRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*Queues), nil
}

func (s *Service) queuesRead(ctx context.Context, w Workspace, r Range) (*Queues, error) {
	current := 5 * time.Minute
	sel := integrationSelector(w)
	rq := "mq_instance, vhost, queue"
	// Counters per queue carry queue_vhost instead of vhost; relabelled so both join.
	rqRate := func(metric string) string {
		return fmt.Sprintf(`sum by (%s) (label_replace(%s, "vhost", "$1", "queue_vhost", "(.+)"))`, rq, rateExpr(metric, sel, current))
	}
	kg := "mq_instance, consumergroup, topic"
	b := s.newBatch(ctx, r)
	b.instant("ready", fmt.Sprintf("sum by (%s) (rabbitmq_queue_messages_ready%s)", rq, sel))
	b.instant("unacked", fmt.Sprintf("sum by (%s) (rabbitmq_queue_messages_unacked%s)", rq, sel))
	b.instant("consumers", fmt.Sprintf("sum by (%s) (rabbitmq_queue_consumers%s)", rq, sel))
	b.instant("publish", rqRate("rabbitmq_queue_messages_published_total"))
	// Deliveries a consumer acknowledges are counted apart from auto-ack ones.
	b.instant("deliver", fmt.Sprintf("(%s) + (%s)", rqRate("rabbitmq_queue_messages_delivered_total"), rqRate("rabbitmq_queue_messages_delivered_ack_total")))
	b.instant("redeliver", rqRate("rabbitmq_queue_messages_redelivered_total"))
	b.instant("oldest", fmt.Sprintf("max by (%s) (time() - (rabbitmq_queue_head_message_timestamp%s > 0))", rq, sel))
	b.instant("lag", fmt.Sprintf("sum by (%s) (kafka_consumergroup_lag%s)", kg, sel))
	b.instant("members", fmt.Sprintf("max by (mq_instance, consumergroup) (kafka_consumergroup_members%s)", sel))
	b.instant("produce", fmt.Sprintf("sum by (mq_instance, topic) (%s)", rateExpr("kafka_topic_partition_current_offset", sel, current)))
	b.instant("consume", fmt.Sprintf("sum by (%s) (%s)", kg, rateExpr("kafka_consumergroup_current_offset", sel, current)))
	b.rangeQuery("backlog", fmt.Sprintf("sum by (queue) (rabbitmq_queue_messages_ready%s)", sel))
	b.rangeQuery("lag", fmt.Sprintf(`sum by (group_topic) (label_join(kafka_consumergroup_lag%s, "group_topic", " → ", "consumergroup", "topic"))`, sel))
	if err := b.wait(); err != nil {
		return nil, err
	}
	qKey := func(labels map[string]string) string {
		return labels["mq_instance"] + "/" + labels["vhost"] + "/" + labels["queue"]
	}
	index := func(name string, key func(map[string]string) string) map[string]float64 {
		m := map[string]float64{}
		for _, sample := range b.samples[name] {
			m[key(sample.Labels)] = sample.Value
		}
		return m
	}
	out := &Queues{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), RabbitMQ: []RabbitQueue{}, Kafka: []KafkaGroup{}}
	unacked, consumers, publish := index("unacked", qKey), index("consumers", qKey), index("publish", qKey)
	deliver, redeliver, oldest := index("deliver", qKey), index("redeliver", qKey), index("oldest", qKey)
	for _, sample := range b.samples["ready"] {
		k := qKey(sample.Labels)
		out.RabbitMQ = append(out.RabbitMQ, RabbitQueue{Instance: sample.Labels["mq_instance"], VHost: sample.Labels["vhost"], Queue: sample.Labels["queue"],
			Ready: number(sample.Value), Unacked: lookup(unacked, k), Consumers: lookup(consumers, k), PublishPS: lookup(publish, k),
			DeliverPS: lookup(deliver, k), RedeliverPS: lookup(redeliver, k), OldestAgeSec: lookup(oldest, k)})
	}
	sort.Slice(out.RabbitMQ, func(i, j int) bool {
		a, b := out.RabbitMQ[i], out.RabbitMQ[j]
		return a.Instance+"/"+a.VHost+"/"+a.Queue < b.Instance+"/"+b.VHost+"/"+b.Queue
	})

	gKey := func(labels map[string]string) string {
		return labels["mq_instance"] + "/" + labels["consumergroup"] + "/" + labels["topic"]
	}
	members := index("members", func(l map[string]string) string { return l["mq_instance"] + "/" + l["consumergroup"] })
	produce := index("produce", func(l map[string]string) string { return l["mq_instance"] + "/" + l["topic"] })
	consume := index("consume", gKey)
	for _, sample := range b.samples["lag"] {
		l := sample.Labels
		out.Kafka = append(out.Kafka, KafkaGroup{Instance: l["mq_instance"], Group: l["consumergroup"], Topic: l["topic"], Lag: number(math.Max(sample.Value, 0)),
			Members: lookup(members, l["mq_instance"]+"/"+l["consumergroup"]), ProducePS: lookup(produce, l["mq_instance"]+"/"+l["topic"]),
			ConsumePS: lookup(consume, gKey(l))})
	}
	sort.Slice(out.Kafka, func(i, j int) bool {
		return out.Kafka[i].Instance+"/"+out.Kafka[i].Group+"/"+out.Kafka[i].Topic < out.Kafka[j].Instance+"/"+out.Kafka[j].Group+"/"+out.Kafka[j].Topic
	})
	out.Backlog = named(b.series["backlog"], "queue", 1)
	out.Lag = named(b.series["lag"], "group_topic", 1)
	return out, nil
}
