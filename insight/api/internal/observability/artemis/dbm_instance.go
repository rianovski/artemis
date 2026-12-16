package artemis

import (
	"context"
	"fmt"
	"regexp"
	"sort"
	"strings"
	"time"
)

// Phase 17.3: Database Monitoring's instance page, after Datadog's — who is
// connected and in what state, what active sessions wait on over time, who
// blocks whom (from the database agent's wait samples), the tables with
// their size, bloat and vacuum, and replication. Metrics carry db_instance;
// the db-o11y lines in Loki carry server_id, which the metrics carry too, so
// the instance's server_id joins the two.

// ConnectionGroup is the sessions of one state, user, application and database.
type ConnectionGroup struct {
	State        string   `json:"state"`
	User         string   `json:"user"`
	Application  string   `json:"application"`
	Database     string   `json:"database"`
	Count        float64  `json:"count"`
	LongestTxSec *float64 `json:"longest_tx_seconds"`
}

// BlockingSession is one session in a blocking tree. Children are the
// sessions it blocks.
type BlockingSession struct {
	PID         string            `json:"pid"`
	QueryID     string            `json:"query_id"`
	Text        string            `json:"text"`
	User        string            `json:"user"`
	Application string            `json:"application"`
	Database    string            `json:"database"`
	State       string            `json:"state"`
	WaitEvent   string            `json:"wait_event"`
	WaitMs      *float64          `json:"wait_ms"`
	TxMs        *float64          `json:"tx_ms"`
	Children    []BlockingSession `json:"children"`
}

// BlockingSnapshot is the blocking seen in one collection pass.
type BlockingSnapshot struct {
	Time    time.Time         `json:"time"`
	Blocked int               `json:"blocked"`
	Roots   []BlockingSession `json:"roots"`
}

// TableStat is one user table.
type TableStat struct {
	Database       string     `json:"database"`
	Schema         string     `json:"schema"`
	Name           string     `json:"name"`
	SizeBytes      *float64   `json:"size_bytes"`
	IndexBytes     *float64   `json:"index_bytes"`
	LiveRows       *float64   `json:"live_rows"`
	DeadRows       *float64   `json:"dead_rows"`
	DeadPct        *float64   `json:"dead_pct"`
	LastAutovacuum *time.Time `json:"last_autovacuum"`
	LastVacuum     *time.Time `json:"last_vacuum"`
	SeqScansPS     *float64   `json:"seq_scans_per_sec"`
	IdxScansPS     *float64   `json:"idx_scans_per_sec"`
}

// Replication is the instance's replication state.
type Replication struct {
	IsReplica  bool     `json:"is_replica"`
	LagSeconds *float64 `json:"lag_seconds"`
}

// DatabaseInstance is the database instance page.
type DatabaseInstance struct {
	Workspace   Workspace `json:"workspace"`
	Range       string    `json:"range"`
	GeneratedAt time.Time `json:"generated_at"`
	Instance    string    `json:"instance"`
	Namespace   string    `json:"namespace"`
	// System is postgresql or mysql.
	System         string             `json:"system"`
	Up             bool               `json:"up"`
	MaxConnections *float64           `json:"max_connections"`
	Connections    []ConnectionGroup  `json:"connections"`
	Waits          []NameCount        `json:"waits"`
	Blocking       []BlockingSnapshot `json:"blocking"`
	// BlockingPasses is how many blocking snapshots the range held (up to
	// the lines read).
	BlockingPasses int         `json:"blocking_passes"`
	Tables         []TableStat `json:"tables"`
	Replication    Replication `json:"replication"`
	// Setup is the agent's latest check of the database's settings, with
	// the SQL that fixes each failing one; empty before the first check.
	Setup        []SetupCheck  `json:"setup"`
	AgentVersion string        `json:"agent_version"`
	ByState      []NamedSeries `json:"connections_by_state"`
	// TablesTotal is how many tables were read; Tables keeps the largest maxInstanceTables.
	TablesTotal int           `json:"tables_total"`
	ByWait      []NamedSeries `json:"active_by_wait"`
	TPS         []NamedSeries `json:"tps"`
}

// SetupCheck is one setting Database Monitoring needs.
type SetupCheck struct {
	Name  string    `json:"name"`
	Title string    `json:"title"`
	OK    bool      `json:"ok"`
	Value string    `json:"value"`
	Fix   string    `json:"fix"`
	Time  time.Time `json:"time"`
}

// setupChecks are the agent's checks in order, with their meaning and fix
// (the same steps as the agent's docs/dbm/postgres-setup.sql).
type setupCheckDef struct{ name, title, fix string }

var setupChecks = []setupCheckDef{
	{"PgStatStatementsEnabled", "pg_stat_statements is installed and readable",
		"-- postgresql.conf (restart): shared_preload_libraries = 'pg_stat_statements'\nCREATE EXTENSION IF NOT EXISTS pg_stat_statements;"},
	{"PgStatStatementsHasRows", "pg_stat_statements has statements", "-- Wait for traffic, or check pg_stat_statements.track (top or all)."},
	{"ComputeQueryIdEnabled", "Query ids are computed (samples join query metrics)", "ALTER SYSTEM SET compute_query_id = 'on';\nSELECT pg_reload_conf();"},
	{"TrackActivityQuerySize", "Query text is long enough to read (4096 or more)", "-- postgresql.conf (restart): track_activity_query_size = 4096"},
	{"TrackIoTiming", "I/O timing is on (disk read time per query)", "ALTER SYSTEM SET track_io_timing = 'on';\nSELECT pg_reload_conf();"},
	{"MonitoringUserPrivileges", "The monitoring user has pg_monitor", "GRANT pg_monitor TO artemis_monitor;"},
	{"ExplainFunction", "Plans are taken through artemis.explain_statement (no table access)",
		"-- Run the agent's docs/dbm/postgres-setup.sql in each database that should have plans."},
}

const (
	maxInstanceTables    = 50
	maxBlockingSnapshots = 5
	maxBlockingLines     = 2000
)

var instanceName = regexp.MustCompile(`^[A-Za-z0-9_.:-]{1,128}$`)

// waitName is Datadog's naming: a session with no wait event is on CPU.
func waitName(labels map[string]string) string {
	kind, event := labels["wait_event_type"], labels["wait_event"]
	switch {
	case kind == "" && event == "":
		return "CPU"
	case event == "":
		return kind
	}
	return kind + ":" + event
}

func secondsTime(v *float64) *time.Time {
	if v == nil || *v <= 0 {
		return nil
	}
	t := time.Unix(int64(*v), 0).UTC()
	return &t
}

// DatabaseInstanceOf reads one PostgreSQL or MySQL instance's page; both
// engines' queries run in one batch and the engine that reports the
// instance fills it.
func (s *Service) DatabaseInstanceOf(ctx context.Context, w Workspace, r Range, instance string) (*DatabaseInstance, error) {
	if !instanceName.MatchString(instance) {
		return nil, ErrInvalidQuery
	}
	key := fmt.Sprintf("db-instance|%s|%s|%s", w.Key(), r.Key, instance)
	if value, ok := s.cached(key); ok {
		return value.(*DatabaseInstance), nil
	}
	current := 5 * time.Minute
	in := "db_instance=" + quote(instance)
	sel := integrationSelector(w, in)
	// Connections are client sessions; background workers have no user.
	clients := integrationSelector(w, in, `backend_type="client backend"`)
	app := integrationSelector(w, in, `usename!="artemis_monitor"`, `backend_type="client backend"`)
	active := integrationSelector(w, in, `usename!="artemis_monitor"`, `state="active"`)
	group := "state, usename, application_name, datname"
	table := "datname, schemaname, relname"
	b := s.newBatch(ctx, r)
	b.instant("up", fmt.Sprintf("max by (namespace, server_id) (pg_up%s)", sel))
	b.instant("max_conn", fmt.Sprintf("max(pg_settings_max_connections%s)", sel))
	b.instant("conn", fmt.Sprintf("sum by (%s) (pg_stat_activity_count%s)", group, clients))
	b.instant("conn_tx", fmt.Sprintf("max by (%s) (pg_stat_activity_max_tx_duration%s)", group, clients))
	// Average active sessions per wait over the whole range: a wait absent at a point counts 0
	// there. avg_over_time on each series averaged only where it existed, so a rare wait read
	// as if it held every point (Top waits above the chart drawn from the same metric).
	step := promDuration(r.Step)
	b.instant("waits", fmt.Sprintf("sort_desc(sum_over_time((sum by (wait_event_type, wait_event) (pg_stat_activity_count%s))[%s:%s]) / scalar(count_over_time((max(pg_up%s))[%s:%s])))",
		active, promDuration(r.Duration), step, sel, promDuration(r.Duration), step))
	for _, metric := range []string{"table_size_bytes", "index_size_bytes", "n_live_tup", "n_dead_tup", "last_autovacuum", "last_vacuum"} {
		b.instant("t_"+metric, fmt.Sprintf("max by (%s) (pg_stat_user_tables_%s%s)", table, metric, sel))
	}
	for _, metric := range []string{"seq_scan", "idx_scan"} {
		b.instant("t_"+metric, fmt.Sprintf("sum by (%s) (%s)", table, rateExpr("pg_stat_user_tables_"+metric, sel, current)))
	}
	b.instant("replica", fmt.Sprintf("max(pg_replication_is_replica%s)", sel))
	b.instant("lag", fmt.Sprintf("max(pg_replication_lag_seconds%s)", sel))
	b.rangeQuery("by_state", fmt.Sprintf("sum by (state) (pg_stat_activity_count%s)", app))
	b.rangeQuery("by_wait", fmt.Sprintf("sum by (wait_event_type) (pg_stat_activity_count%s)", active))
	b.rangeQuery("tps", fmt.Sprintf("sum(%s) + sum(%s)", rateExpr("pg_stat_database_xact_commit", sel, r.Window), rateExpr("pg_stat_database_xact_rollback", sel, r.Window)))
	mysqlInstanceQueries(b, w, r, in)
	mssqlInstanceQueries(b, w, r, in)
	if err := b.wait(); err != nil {
		return nil, err
	}
	out := &DatabaseInstance{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), Instance: instance, System: "postgresql",
		Connections: []ConnectionGroup{}, Waits: []NameCount{}, Blocking: []BlockingSnapshot{}, Tables: []TableStat{}}
	if len(b.samples["up"]) == 0 && len(b.samples["my_up"]) > 0 {
		serverID := fillMySQL(out, b)
		return s.finishInstance(ctx, w, r, b, out, serverID, mysqlSetupChecks, key)
	}
	if len(b.samples["up"]) == 0 && len(b.samples["ms_up"]) > 0 {
		serverID := fillMSSQL(out, b)
		return s.finishInstance(ctx, w, r, b, out, serverID, mssqlSetupChecks, key)
	}
	var serverID string
	for _, sample := range b.samples["up"] {
		out.Up = out.Up || sample.Value >= 1
		out.Namespace = sample.Labels["namespace"]
		serverID = sample.Labels["server_id"]
	}
	if v := b.samples["max_conn"]; len(v) > 0 {
		out.MaxConnections = number(v[0].Value)
	}

	groupKey := func(l map[string]string) string {
		return l["state"] + "\x00" + l["usename"] + "\x00" + l["application_name"] + "\x00" + l["datname"]
	}
	longest := map[string]float64{}
	for _, sample := range b.samples["conn_tx"] {
		longest[groupKey(sample.Labels)] = sample.Value
	}
	for _, sample := range b.samples["conn"] {
		if sample.Value <= 0 {
			continue
		}
		l := sample.Labels
		// An idle session holds no transaction; the exporter's clock can sit a little ahead of
		// the server's, so a fresh transaction reads a few ms below zero.
		tx := lookup(longest, groupKey(l))
		if l["state"] == "idle" {
			tx = nil
		} else if tx != nil && *tx < 0 {
			zero := 0.0
			tx = &zero
		}
		out.Connections = append(out.Connections, ConnectionGroup{State: l["state"], User: l["usename"], Application: l["application_name"],
			Database: l["datname"], Count: sample.Value, LongestTxSec: tx})
	}
	sort.Slice(out.Connections, func(i, j int) bool {
		if out.Connections[i].Count != out.Connections[j].Count {
			return out.Connections[i].Count > out.Connections[j].Count
		}
		a, c := out.Connections[i], out.Connections[j]
		return a.State+a.User+a.Application+a.Database < c.State+c.User+c.Application+c.Database
	})

	for _, sample := range b.samples["waits"] {
		if sample.Value > 0 {
			out.Waits = append(out.Waits, NameCount{Name: waitName(sample.Labels), Count: sample.Value})
		}
	}
	sort.Slice(out.Waits, func(i, j int) bool { return out.Waits[i].Count > out.Waits[j].Count })

	tableKey := func(l map[string]string) string { return l["datname"] + "/" + l["schemaname"] + "/" + l["relname"] }
	metric := func(name string) map[string]float64 {
		m := map[string]float64{}
		for _, sample := range b.samples["t_"+name] {
			m[tableKey(sample.Labels)] = sample.Value
		}
		return m
	}
	size, index, live, dead, autovac, vac, seq, idx := metric("table_size_bytes"), metric("index_size_bytes"), metric("n_live_tup"),
		metric("n_dead_tup"), metric("last_autovacuum"), metric("last_vacuum"), metric("seq_scan"), metric("idx_scan")
	for _, sample := range b.samples["t_table_size_bytes"] {
		l, k := sample.Labels, tableKey(sample.Labels)
		row := TableStat{Database: l["datname"], Schema: l["schemaname"], Name: l["relname"], SizeBytes: lookup(size, k), IndexBytes: lookup(index, k),
			LiveRows: lookup(live, k), DeadRows: lookup(dead, k), LastAutovacuum: secondsTime(lookup(autovac, k)), LastVacuum: secondsTime(lookup(vac, k)),
			SeqScansPS: lookup(seq, k), IdxScansPS: lookup(idx, k)}
		if total := live[k] + dead[k]; total > 0 {
			row.DeadPct = number(100 * dead[k] / total)
		}
		out.Tables = append(out.Tables, row)
	}
	sort.Slice(out.Tables, func(i, j int) bool {
		a, c := out.Tables[i].SizeBytes, out.Tables[j].SizeBytes
		if a == nil || c == nil {
			return c == nil && a != nil
		}
		return *a > *c
	})
	out.TablesTotal = len(out.Tables)
	if len(out.Tables) > maxInstanceTables {
		out.Tables = out.Tables[:maxInstanceTables]
	}

	if v := b.samples["replica"]; len(v) > 0 {
		out.Replication.IsReplica = v[0].Value >= 1
	}
	if v := b.samples["lag"]; len(v) > 0 && out.Replication.IsReplica {
		out.Replication.LagSeconds = number(v[0].Value)
	}
	// A count with no state label (the exporter's total) is not a state of its own.
	out.ByState = []NamedSeries{}
	for _, line := range named(b.series["by_state"], "state", 1) {
		if line.Name != "total" {
			out.ByState = append(out.ByState, line)
		}
	}
	out.ByWait = named(b.series["by_wait"], "wait_event_type", 1)
	for i := range out.ByWait {
		if out.ByWait[i].Name == "total" {
			out.ByWait[i].Name = "CPU"
		}
	}
	out.TPS = named(b.series["tps"], "", 1)
	return s.finishInstance(ctx, w, r, b, out, serverID, setupChecks, key)
}

// finishInstance adds what the database agent logged (blocking, setup) to
// an instance page and caches it.
func (s *Service) finishInstance(ctx context.Context, w Workspace, r Range, b *batch, out *DatabaseInstance, serverID string,
	checks []setupCheckDef, key string) (*DatabaseInstance, error) {
	if serverID != "" && s.lt != nil {
		snapshots, passes, err := s.blockingOf(ctx, w, b.at.Add(-r.Duration), b.at, serverID)
		if err != nil {
			return nil, err
		}
		out.Blocking, out.BlockingPasses = snapshots, passes
		if out.Setup, out.AgentVersion, err = s.setupOf(ctx, w, b.at, serverID, checks); err != nil {
			return nil, err
		}
	}
	if out.Setup == nil {
		out.Setup = []SetupCheck{}
	}
	s.remember(key, out)
	return out, nil
}

// dboLine is one session as the database agent sampled it.
type dboLine struct {
	time      time.Time
	pid       string
	queryID   string
	user      string
	app       string
	database  string
	state     string
	waitEvent string
	waitMs    *float64
	txMs      *float64
	blockers  []string
}

func parseDBOLine(t time.Time, line string) dboLine {
	d := dboLine{time: t, pid: logfmtValue(line, "pid"), queryID: logfmtValue(line, "queryid"), user: logfmtValue(line, "user"),
		app: logfmtValue(line, "app"), database: logfmtValue(line, "datname"), state: logfmtValue(line, "state"),
		waitEvent: logfmtValue(line, "wait_event_name"), waitMs: parseDurationText(logfmtValue(line, "wait_time")),
		txMs: parseDurationText(logfmtValue(line, "xact_time"))}
	// The agent joins blockers with spaces in wait_event lines and with
	// commas in activity lines.
	d.blockers = strings.FieldsFunc(strings.Trim(logfmtValue(line, "blocked_by_pids"), "[]"), func(r rune) bool { return r == ' ' || r == ',' })
	return d
}

// passes groups lines more than gap apart into separate passes; with gap 0,
// lines of one pass share a time.
func passes(lines []dboLine, gap time.Duration) [][]dboLine {
	sort.Slice(lines, func(i, j int) bool { return lines[i].time.Before(lines[j].time) })
	var out [][]dboLine
	for i, l := range lines {
		if i == 0 || l.time.Sub(lines[i-1].time) > gap {
			out = append(out, nil)
		}
		out[len(out)-1] = append(out[len(out)-1], l)
	}
	return out
}

// blockingTree builds the trees of one pass: roots are blockers nobody
// blocks. Sessions only known as a blocker are filled from samples (the
// pass's query samples, by pid). Cycles (deadlocks before they resolve) are
// cut where they close.
func blockingTree(blocked []dboLine, samples map[string]dboLine) []BlockingSession {
	children := map[string][]string{}
	isBlocked := map[string]bool{}
	info := map[string]dboLine{}
	for pid, l := range samples {
		info[pid] = l
	}
	for _, l := range blocked {
		info[l.pid] = l
		isBlocked[l.pid] = true
		for _, by := range l.blockers {
			children[by] = append(children[by], l.pid)
		}
	}
	var build func(pid string, seen map[string]bool) BlockingSession
	build = func(pid string, seen map[string]bool) BlockingSession {
		l := info[pid]
		node := BlockingSession{PID: pid, QueryID: l.queryID, User: l.user, Application: l.app, Database: l.database, State: l.state,
			WaitEvent: l.waitEvent, WaitMs: l.waitMs, TxMs: l.txMs, Children: []BlockingSession{}}
		seen[pid] = true
		kids := append([]string(nil), children[pid]...)
		sort.Strings(kids)
		for _, kid := range kids {
			if !seen[kid] {
				node.Children = append(node.Children, build(kid, seen))
			}
		}
		return node
	}
	var roots []string
	for pid := range children {
		if !isBlocked[pid] {
			roots = append(roots, pid)
		}
	}
	if len(roots) == 0 {
		// Everyone blocked by everyone: a deadlock; start anywhere.
		for pid := range children {
			roots = append(roots, pid)
		}
		if len(roots) > 1 {
			sort.Strings(roots)
			roots = roots[:1]
		}
	}
	sort.Strings(roots)
	out := make([]BlockingSession, 0, len(roots))
	seen := map[string]bool{}
	for _, pid := range roots {
		out = append(out, build(pid, seen))
	}
	return out
}

func collectQueryIDs(nodes []BlockingSession, ids map[string]bool) {
	for _, n := range nodes {
		if n.QueryID != "" {
			ids[n.QueryID] = true
		}
		collectQueryIDs(n.Children, ids)
	}
}

func fillTexts(nodes []BlockingSession, texts map[string]string) {
	for i := range nodes {
		nodes[i].Text = texts[nodes[i].QueryID]
		fillTexts(nodes[i].Children, texts)
	}
}

// blockingOf reads the agent's blocking snapshots (op="activity", written
// while a session is blocked, every line of one snapshot at the same time):
// the latest few as trees, and how many the range held.
func (s *Service) blockingOf(ctx context.Context, w Workspace, start, end time.Time, serverID string) ([]BlockingSnapshot, int, error) {
	// op and server_id are structured metadata, not stream labels: they
	// filter in the pipeline.
	query := fmt.Sprintf(`{cluster=%s, project=%s, source="dbo"} | op="activity" | server_id=%s`, quote(w.Cluster), quote(w.Project), quote(serverID))
	streams, err := s.lt.LokiStreams(ctx, query, start, end, maxBlockingLines)
	if err != nil {
		return nil, 0, err
	}
	var lines []dboLine
	for _, stream := range streams {
		for _, e := range stream.Lines {
			lines = append(lines, parseDBOLine(e.Time, e.Line))
		}
	}
	groups := passes(lines, 0)
	total := len(groups)
	if len(groups) > maxBlockingSnapshots {
		groups = groups[len(groups)-maxBlockingSnapshots:]
	}
	snapshots := make([]BlockingSnapshot, 0, len(groups))
	ids := map[string]bool{}
	for i := len(groups) - 1; i >= 0; i-- {
		group := groups[i]
		var blocked []dboLine
		holders := map[string]dboLine{}
		pids := map[string]bool{}
		for _, l := range group {
			if len(l.blockers) > 0 {
				blocked = append(blocked, l)
				pids[l.pid] = true
			} else {
				holders[l.pid] = l
			}
		}
		if len(blocked) == 0 {
			total--
			continue
		}
		snap := BlockingSnapshot{Time: group[0].time.UTC(), Blocked: len(pids), Roots: blockingTree(blocked, holders)}
		collectQueryIDs(snap.Roots, ids)
		snapshots = append(snapshots, snap)
	}
	list := make([]string, 0, len(ids))
	for id := range ids {
		list = append(list, id)
	}
	texts := s.statementTexts(ctx, w, list)
	for i := range snapshots {
		fillTexts(snapshots[i].Roots, texts)
	}
	return snapshots, total, nil
}

// setupOf reads the agent's latest health checks (taken hourly) of the
// instance.
func (s *Service) setupOf(ctx context.Context, w Workspace, end time.Time, serverID string, checks []setupCheckDef) ([]SetupCheck, string, error) {
	query := fmt.Sprintf(`{cluster=%s, project=%s, source="dbo"} | op="health_status" | server_id=%s`, quote(w.Cluster), quote(w.Project), quote(serverID))
	streams, err := s.lt.LokiStreams(ctx, query, end.Add(-3*time.Hour), end, 200)
	if err != nil {
		return nil, "", err
	}
	type seen struct {
		ok    bool
		value string
		at    time.Time
	}
	latest := map[string]seen{}
	for _, stream := range streams {
		for _, e := range stream.Lines {
			name := logfmtValue(e.Line, "check")
			if old, ok := latest[name]; !ok || e.Time.After(old.at) {
				latest[name] = seen{ok: logfmtValue(e.Line, "result") == "true", value: logfmtValue(e.Line, "value"), at: e.Time}
			}
		}
	}
	version := strings.TrimPrefix(latest["AlloyVersion"].value, "artemis-sensor ")
	var out []SetupCheck
	for _, c := range checks {
		got, ok := latest[c.name]
		if !ok {
			continue
		}
		check := SetupCheck{Name: c.name, Title: c.title, OK: got.ok, Value: got.value, Time: got.at.UTC()}
		if !got.ok {
			check.Fix = c.fix
		}
		out = append(out, check)
	}
	return out, version, nil
}
