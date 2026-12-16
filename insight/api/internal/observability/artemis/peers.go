package artemis

import (
	"cmp"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"log"
	"net"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"
)

// Phase 15.2: named peers. The service graph names a call's other end by
// whatever the client span carried, which for a database, a broker or an
// outside API is a bare address. A page must never show an address or a
// hostname (product owner, 2026-11-10), so every peer is resolved here into a
// Peer: a service by its name, a pod address by the pod's service, and any
// other endpoint by what it is (PostgreSQL 1, Redis 2, Internet (HTTPS), …).
// Nothing in a Peer is an address; the id is a hash.

// Peer kinds.
const (
	PeerService    = "service"
	PeerDatabase   = "database"
	PeerCache      = "cache"
	PeerQueue      = "queue"
	PeerExternal   = "external"
	PeerPrivate    = "private"
	PeerKubernetes = "kubernetes"
	PeerLocal      = "local"
)

// Peer is the other end of a call, named without an address.
type Peer struct {
	// ID is stable per workspace: the service name for a service, otherwise a
	// hash of the address and port.
	ID   string `json:"id"`
	Name string `json:"name"`
	Kind string `json:"kind"`
	// System is the technology when known: postgresql, redis, kafka, http, …
	System string `json:"system"`
}

// peerTTL is how long the resolver's two reads are reused.
const peerTTL = 60 * time.Second

// addrInfo is what the client spans say about calls to one address.
type addrInfo struct {
	Port   int
	System string
	DBName string
	Rate   float64
}

// peerTable resolves graph peer names for one workspace.
type peerTable struct {
	ws Workspace
	// podService maps a pod address to its service; an address that several
	// pods share (host network) is absent.
	podService map[string]string
	// known are the service names the workspace's pods carry.
	known map[string]bool
	// workloads are the Deployment and StatefulSet names of the workspace's
	// pods: a bare name is shown only when it is a service or one of these.
	workloads map[string]bool
	// addrs is what client spans told about each address.
	addrs map[string]addrInfo
	// universe lists, per numbering group, the ids seen in the client spans,
	// so a "PostgreSQL 2" keeps its number on every page.
	universe map[string][]string
	// aliases maps a Kubernetes Service name to the one application its pods
	// carry (artemis_service_backend, agent 0.16.3); a Service whose pods are
	// several applications, or whose name is used in several namespaces by
	// different ones, is absent.
	aliases map[string]string
	// hairpins maps client service + "\x00" + address to the workspace's own
	// service that answered those calls: an application that calls its own
	// public hostname reaches the cluster's gateway through the internet
	// (hairpin.go).
	hairpins map[string]string
	// dbAt maps a database name the spans gave (db.namespace, db.name) to the
	// address it was reached at: Tempo's service graph names a database call
	// by the database, not the address.
	dbAt map[string]string
}

func newPeerTable(w Workspace) *peerTable {
	return &peerTable{ws: w, podService: map[string]string{}, known: map[string]bool{}, workloads: map[string]bool{}, addrs: map[string]addrInfo{}, universe: map[string][]string{}, aliases: map[string]string{}, hairpins: map[string]string{}, dbAt: map[string]string{}}
}

// peerResolver reads the two things names come from (pod addresses and client
// spans), cached for a minute per workspace. It always returns a usable
// table: a failed read leaves that part empty, so classification falls back
// to the address and port, and err says what failed.
func (s *Service) peerResolver(ctx context.Context, w Workspace, r Range) (*peerTable, error) {
	key := "peers|" + w.Key()
	s.mu.Lock()
	entry, ok := s.cache[key]
	fresh := ok && s.now().Sub(entry.at) <= peerTTL
	s.mu.Unlock()
	if fresh {
		return entry.value.(*peerTable), nil
	}
	table := newPeerTable(w)
	at := s.now().Truncate(cacheTTL)
	if !r.End.IsZero() {
		at = r.End
	}
	// firstErr is a failed metrics read (pods, tags, owners): without those the
	// table is not kept. tempoErr is a failed span read: the table is kept for a
	// shorter while, or every page re-ran the reads that had just timed out.
	var firstErr, tempoErr error
	cluster := quote(w.Cluster)
	// Only the workspace's own pods are named: another project's services
	// are not this workspace's to see.
	pods, err := s.q.Query(ctx, inPods(w, fmt.Sprintf(`max by (cluster, namespace, pod, pod_ip) (kube_pod_info{cluster=%s,pod_ip!=""})`, cluster)), at)
	if err != nil {
		firstErr = err
	}
	tags, err := s.q.Query(ctx, fmt.Sprintf(`group by (namespace, pod, service) (artemis_pod_tags{cluster=%s,project=%s,service!=""})`, cluster, quote(w.Project)), at)
	if err != nil && firstErr == nil {
		firstErr = err
	}
	table.loadPods(pods, tags)
	owners, err := s.q.Query(ctx, inPods(w, fmt.Sprintf(`max by (cluster, namespace, pod, owner_kind, owner_name) (artemis_pod_owner{cluster=%s})`, cluster)), at)
	if err != nil && firstErr == nil {
		firstErr = err
	}
	table.loadOwners(owners)
	backends, err := s.q.Query(ctx, fmt.Sprintf(`group by (namespace, k8s_service, service) (artemis_service_backend{cluster=%s,project=%s,service!=""})`, cluster, quote(w.Project)), at)
	if err != nil && firstErr == nil {
		firstErr = err
	}
	table.loadAliases(backends)
	if s.lt != nil {
		// The last hour of client spans names the peers, whatever the range: the
		// table is kept per workspace, not per range, and 24 hours of span
		// metrics timed out (peers took 9-10 s of a 24h service page).
		span := time.Hour
		end := s.endOf(r)
		// Every Tempo read at once inside one 8 s budget: one after another (8 s
		// for the peer spans, 8 more for hairpins) the service page waited 12-16 s.
		queries := append(peerSpansTraceQL(w), hairpinServerTraceQL(w), hairpinClientTraceQL(w))
		results := make([][]Series, len(queries))
		failed := make([]error, len(queries))
		tctx, cancel := context.WithTimeout(ctx, 8*time.Second)
		var wg sync.WaitGroup
		for i, q := range queries {
			wg.Add(1)
			go func() {
				defer wg.Done()
				results[i], failed[i] = s.lt.TempoMetrics(tctx, q, end.Add(-span), end, stepFor(span))
			}()
		}
		wg.Wait()
		cancel()
		spans := len(queries) - 2
		for i := 0; i < spans; i++ {
			if failed[i] != nil {
				log.Printf("observability: peer names without span attributes for %s: %v", w.Key(), failed[i])
				tempoErr = failed[i]
				continue
			}
			table.loadSpans(results[i])
		}
		if failed[spans] == nil && failed[spans+1] == nil {
			applyHairpins(table, results[spans], results[spans+1])
		} else if tempoErr == nil {
			tempoErr = cmp.Or(failed[spans], failed[spans+1])
		}
	}
	// A table with nothing from the first read is not worth a minute; one
	// without span names is kept three quarters of it (45 s), so a trace store
	// that keeps timing out is not asked again by every page.
	if firstErr == nil {
		at := s.now()
		if tempoErr != nil {
			at = at.Add(-peerTTL / 4)
		}
		s.mu.Lock()
		s.cache[key] = cacheEntry{at: at, value: table}
		s.mu.Unlock()
	}
	return table, cmp.Or(firstErr, tempoErr)
}

// peerSpanGroups is the most attributes Tempo groups a metrics query by; a
// query with more is refused ("metrics group by 8 values not yet supported").
const peerSpanGroups = 5

// peerSpansTraceQL is the rate of the workspace's client spans by the
// attributes that say what the other end is. Tempo groups by at most five,
// so it is four queries, each naming the address and port; loadSpans keeps
// the system and database name any of them saw for an address.
func peerSpansTraceQL(w Workspace) []string {
	spans := "{ " + traceQLWorkspace(w) + " && kind=client } | rate() by ("
	return []string{
		spans + "span.server.address, span.server.port, span.db.system.name, span.db.system, span.db.namespace)",
		spans + "span.server.address, span.server.port, span.messaging.system, span.rpc.system)",
		spans + "span.network.peer.address, span.server.port, span.db.system.name, span.db.system, span.db.namespace)",
		// db.name is db.namespace before semantic conventions 1.26, still what most agents send.
		spans + "span.server.address, span.server.port, span.db.name)",
	}
}

func (t *peerTable) loadPods(pods, tags []Sample) {
	service := map[string]string{}
	for _, sample := range tags {
		service[sample.Labels["namespace"]+"/"+sample.Labels["pod"]] = sample.Labels["service"]
		t.known[sample.Labels["service"]] = true
	}
	ambiguous := map[string]bool{}
	for _, sample := range pods {
		ip := sample.Labels["pod_ip"]
		name := service[sample.Labels["namespace"]+"/"+sample.Labels["pod"]]
		if name == "" {
			name = podWorkloadName(sample.Labels["pod"])
		}
		if name == "" || ip == "" {
			continue
		}
		if prev, ok := t.podService[ip]; ok && prev != name {
			ambiguous[ip] = true
		}
		t.podService[ip] = name
	}
	for ip := range ambiguous {
		delete(t.podService, ip)
	}
}

// loadAliases keeps each Kubernetes Service name that names exactly one
// application.
func (t *peerTable) loadAliases(backends []Sample) {
	apps := map[string]map[string]bool{}
	for _, sample := range backends {
		name, app := sample.Labels["k8s_service"], sample.Labels["service"]
		if name == "" || app == "" {
			continue
		}
		if apps[name] == nil {
			apps[name] = map[string]bool{}
		}
		apps[name][app] = true
	}
	for name, set := range apps {
		if len(set) != 1 {
			continue
		}
		for app := range set {
			t.aliases[name] = app
		}
	}
}

// serviceOf is the application a bare graph name means: itself when it is
// one, the application a Kubernetes Service of that name selects, or, for an
// agent too old to say, the name less a "-service"/"-svc" suffix when that is
// exactly an application or workload of the workspace.
func (t *peerTable) serviceOf(name string, known map[string]bool) string {
	isApp := func(n string) bool { return n != "" && (known[n] || t.known[n] || t.workloads[n]) }
	if isApp(name) {
		return name
	}
	if app := t.aliases[name]; app != "" {
		return app
	}
	for _, suffix := range []string{"-service", "-svc", "-srv"} {
		if base := strings.TrimSuffix(name, suffix); base != name && isApp(base) {
			return base
		}
	}
	return ""
}

// loadOwners keeps the names of the Deployments and StatefulSets that own the
// workspace's pods.
func (t *peerTable) loadOwners(owners []Sample) {
	for _, sample := range owners {
		switch sample.Labels["owner_kind"] {
		case "Deployment", "StatefulSet", "ReplicaSet":
			name := sample.Labels["owner_name"]
			if sample.Labels["owner_kind"] == "ReplicaSet" {
				name = replicaSetHash.ReplaceAllString(name, "")
			}
			if name != "" {
				t.workloads[name] = true
			}
		}
	}
}

func spanLabel(labels map[string]string, key string) string {
	v := labels[key]
	if v == "nil" {
		return ""
	}
	return v
}

func (t *peerTable) loadSpans(series []Series) {
	for _, se := range series {
		addr := spanLabel(se.Labels, "span.server.address")
		if addr == "" {
			addr = spanLabel(se.Labels, "span.network.peer.address")
		}
		if addr == "" {
			continue
		}
		rate := 0.0
		for _, p := range se.Points {
			rate += p.V
		}
		port, _ := strconv.Atoi(spanLabel(se.Labels, "span.server.port"))
		system := ""
		for _, k := range []string{"span.db.system.name", "span.db.system", "span.messaging.system", "span.rpc.system"} {
			if v := normalizeSystem(spanLabel(se.Labels, k)); v != "" {
				system = v
				break
			}
		}
		dbName := safeDBName(spanLabel(se.Labels, "span.db.namespace"))
		if dbName == "" {
			dbName = safeDBName(spanLabel(se.Labels, "span.db.name"))
		}
		if dbName != "" && t.dbAt[dbName] == "" {
			t.dbAt[dbName] = addr
		}
		info := addrInfo{Port: port, System: system, DBName: dbName, Rate: rate}
		prev, ok := t.addrs[addr]
		// The busiest port wins, but a system seen on any of them is kept.
		if !ok || info.Rate > prev.Rate {
			if info.System == "" {
				info.System = prev.System
			}
			if info.DBName == "" {
				info.DBName = prev.DBName
			}
			t.addrs[addr] = info
		} else {
			if prev.System == "" {
				prev.System = info.System
			}
			if prev.DBName == "" {
				prev.DBName = info.DBName
			}
			t.addrs[addr] = prev
		}
	}
	// Number the private endpoints the spans know of.
	groups := map[string]map[string]bool{}
	for addr, info := range t.addrs {
		if !isPrivateHost(addr) || t.podService[addr] != "" {
			continue
		}
		port := info.Port
		peer, group := classifyPrivate(t.ws, addr, port, info)
		if group == "" {
			continue
		}
		if groups[group] == nil {
			groups[group] = map[string]bool{}
		}
		groups[group][peer.ID] = true
	}
	for group, ids := range groups {
		list := make([]string, 0, len(ids))
		for id := range ids {
			list = append(list, id)
		}
		sort.Strings(list)
		t.universe[group] = list
	}
}

var (
	replicaSetSuffix = regexp.MustCompile(`-[a-f0-9]{8,10}-[a-z0-9]{5}$`)
	podSuffix        = regexp.MustCompile(`-[a-z0-9]{5}$`)
	ordinalSuffix    = regexp.MustCompile(`-\d+$`)
	jobSuffix        = regexp.MustCompile(`-\d{6,}(-[a-z0-9]{5})?$`)
	dbNameSafe       = regexp.MustCompile(`^[A-Za-z0-9_-]{1,63}$`)
	systemNameSafe   = regexp.MustCompile(`^[a-z0-9._-]{1,30}$`)
)

// podWorkloadName is the workload a pod name belongs to, with the hash a
// ReplicaSet, DaemonSet, Job or StatefulSet adds removed.
func podWorkloadName(pod string) string {
	switch {
	case replicaSetSuffix.MatchString(pod):
		return replicaSetSuffix.ReplaceAllString(pod, "")
	case jobSuffix.MatchString(pod):
		return jobSuffix.ReplaceAllString(pod, "")
	case ordinalSuffix.MatchString(pod):
		return ordinalSuffix.ReplaceAllString(pod, "")
	case podSuffix.MatchString(pod):
		return podSuffix.ReplaceAllString(pod, "")
	}
	return pod
}

func safeDBName(name string) string {
	if name == "nil" || !dbNameSafe.MatchString(name) || net.ParseIP(name) != nil {
		return ""
	}
	return name
}

// normalizeSystem maps the names instrumentation uses to one spelling.
func normalizeSystem(value string) string {
	v := strings.ToLower(strings.TrimSpace(value))
	switch v {
	case "", "nil":
		return ""
	case "postgresql", "postgres", "pg":
		return "postgresql"
	case "mysql":
		return "mysql"
	case "mariadb":
		return "mariadb"
	case "mssql", "microsoft.sql_server", "sqlserver":
		return "mssql"
	case "redis", "valkey":
		return "redis"
	case "mongodb", "mongo":
		return "mongodb"
	case "elasticsearch", "opensearch":
		return "elasticsearch"
	case "kafka":
		return "kafka"
	case "rabbitmq":
		return "rabbitmq"
	case "grpc":
		return "grpc"
	case "http", "https":
		return "http"
	}
	if systemNameSafe.MatchString(v) {
		return v
	}
	return ""
}

// systemOfPort is the technology a well-known port implies.
func systemOfPort(port int) string {
	switch port {
	case 5432:
		return "postgresql"
	case 3306:
		return "mysql"
	case 1433:
		return "mssql"
	case 6379, 6380:
		return "redis"
	case 27017:
		return "mongodb"
	case 9092:
		return "kafka"
	case 5672, 5671:
		return "rabbitmq"
	case 9200:
		return "elasticsearch"
	case 443, 80:
		return "http"
	}
	return ""
}

var systemTitles = map[string]string{
	"postgresql": "PostgreSQL", "mysql": "MySQL", "mariadb": "MariaDB", "mssql": "SQL Server", "redis": "Redis", "mongodb": "MongoDB",
	"elasticsearch": "Elasticsearch", "kafka": "Kafka", "rabbitmq": "RabbitMQ", "grpc": "gRPC", "http": "HTTP",
}

// systemKind is the peer kind a technology makes, "" for generic ones.
func systemKind(system string) string {
	switch system {
	case "postgresql", "mysql", "mariadb", "mssql", "mongodb", "elasticsearch", "cassandra", "oracle", "db2", "cockroachdb", "clickhouse":
		return PeerDatabase
	case "redis", "memcached":
		return PeerCache
	case "kafka", "rabbitmq", "activemq", "nats", "pulsar", "sqs", "servicebus":
		return PeerQueue
	}
	return ""
}

func systemTitle(system string) string {
	if t, ok := systemTitles[system]; ok {
		return t
	}
	if system == "" {
		return ""
	}
	return strings.ToUpper(system[:1]) + system[1:]
}

func peerHash(w Workspace, host string, port int) string {
	sum := sha256.Sum256([]byte(w.Key() + "\x00" + host + "\x00" + strconv.Itoa(port)))
	return hex.EncodeToString(sum[:])[:10]
}

// splitHostPort splits "host:port" and leaves a bare IPv6 address whole.
func splitHostPort(name string) (string, int) {
	if net.ParseIP(name) != nil {
		return name, 0
	}
	if i := strings.LastIndexByte(name, ':'); i > 0 {
		if port, err := strconv.Atoi(name[i+1:]); err == nil {
			return strings.Trim(name[:i], "[]"), port
		}
	}
	return strings.Trim(name, "[]"), 0
}

var clusterSuffixes = []string{".svc", ".svc.cluster.local", ".cluster.local", ".local", ".internal", ".lan", ".home.arpa"}

func clusterHost(host string) bool {
	h := strings.ToLower(strings.TrimSuffix(host, "."))
	for _, suffix := range clusterSuffixes {
		if strings.HasSuffix(h, suffix) || strings.Contains(h, ".svc.") {
			return true
		}
	}
	return false
}

// isPrivateHost is true for private, CGNAT, unique-local and link-local
// addresses and for names that only resolve inside a cluster or network.
func isPrivateHost(host string) bool {
	if ip := net.ParseIP(host); ip != nil {
		return isPrivateIP(ip)
	}
	return clusterHost(host)
}

var cgnat = func() *net.IPNet { _, n, _ := net.ParseCIDR("100.64.0.0/10"); return n }()

func isPrivateIP(ip net.IP) bool {
	return ip.IsPrivate() || ip.IsLinkLocalUnicast() || ip.IsLinkLocalMulticast() || cgnat.Contains(ip)
}

func isLocalHost(host string) bool {
	h := strings.ToLower(host)
	if h == "localhost" {
		return true
	}
	ip := net.ParseIP(h)
	return ip != nil && ip.IsLoopback()
}

// looksLikeHost is true for anything that is, or looks like, an address or a
// hostname: such a string is never shown.
func looksLikeHost(name string) bool {
	return net.ParseIP(strings.Trim(name, "[]")) != nil || strings.ContainsAny(name, ".:")
}

// classifyPrivate names a private endpoint that is not a pod. group is the
// numbering group ("" when the peer is named by its database).
func classifyPrivate(w Workspace, host string, port int, info addrInfo) (Peer, string) {
	if info.Port != 0 {
		port = info.Port
	}
	system := info.System
	if system == "" {
		system = systemOfPort(port)
	}
	id := "ep-" + peerHash(w, host, port)
	kind := systemKind(system)
	if kind == "" {
		kind = PeerPrivate
	}
	peer := Peer{ID: id, Kind: kind, System: system}
	group := "private"
	title := systemTitle(system)
	if kind != PeerPrivate && title != "" {
		group = system
		peer.Name = title
		if info.DBName != "" && kind == PeerDatabase {
			peer.Name = title + " · " + info.DBName
			return peer, ""
		}
	} else {
		peer.Name = "Private endpoint"
	}
	return peer, group
}

// classifyPublic names an address or hostname outside the network: it is
// the internet, one node per technology.
func classifyPublic(host string, port int, info addrInfo) Peer {
	if info.Port != 0 {
		port = info.Port
	}
	system := info.System
	if system == "" {
		system = systemOfPort(port)
	}
	tag, label := "other", ""
	switch {
	case system == "http" && port == 80:
		tag, label = "http", "HTTP"
	case system == "http" || port == 443:
		tag, label, system = "https", "HTTPS", "http"
	case system != "":
		tag, label = system, systemTitle(system)
	}
	name := "Internet"
	if label != "" {
		name += " (" + label + ")"
	}
	return Peer{ID: "internet-" + tag, Name: name, Kind: PeerExternal, System: system}
}

// resolveOne classifies one graph peer name. known are service names that
// have traces or running pods; numbering of unnamed endpoints is applied by
// resolveAll. hint is the graph's kind for the call (database, queue): an
// endpoint the spans give no technology for is still named by it, "Database
// 2" rather than "Private endpoint 2", so an integration page can list it.
func (t *peerTable) resolveOne(name string, known map[string]bool, hint string) (Peer, string) {
	peer, group := t.classifyName(name, known)
	if peer.Kind == PeerPrivate && (hint == PeerDatabase || hint == PeerQueue) {
		peer.Kind = hint
		peer.Name = map[string]string{PeerDatabase: "Database", PeerQueue: "Queue"}[hint]
		group = hint
	}
	return peer, group
}

func (t *peerTable) classifyName(name string, known map[string]bool) (Peer, string) {
	host, port := splitHostPort(name)
	lower := strings.ToLower(host)
	switch {
	case isTracerAgent(host, port):
		return tracerPeer(), ""
	case lower == "kubernetes" || strings.HasPrefix(lower, "kubernetes.default"):
		return Peer{ID: "kubernetes", Name: "Kubernetes API", Kind: PeerKubernetes}, ""
	case isLocalHost(host):
		return Peer{ID: "localhost", Name: "Same pod (localhost)", Kind: PeerLocal}, ""
	case lower == "user":
		// Tempo's name for a caller that is not instrumented, not a host.
		// Usually a pod that called through a Service address, which the
		// graph cannot pair with the caller's own span.
		return Peer{ID: "user", Name: "Untraced callers", Kind: PeerExternal}, ""
	case known[name] || t.known[name] || t.workloads[name]:
		return Peer{ID: name, Name: name, Kind: PeerService}, ""
	}
	if !strings.ContainsAny(host, ".:") {
		// A bare name: an application, or a Kubernetes Service named after
		// one (the agent names a ClusterIP by its Service), possibly with
		// its port ("temporal:7233").
		if app := t.serviceOf(host, known); app != "" {
			return Peer{ID: app, Name: app, Kind: PeerService}, ""
		}
	}
	ip := net.ParseIP(host)
	info := t.addrs[host]
	if info.Port == 0 && name != host {
		info = t.addrs[name]
	}
	switch {
	case ip != nil:
		if svc := t.podService[host]; svc != "" {
			return Peer{ID: svc, Name: svc, Kind: PeerService}, ""
		}
		if isPrivateIP(ip) {
			return classifyPrivate(t.ws, host, port, info)
		}
		return classifyPublic(host, port, info), ""
	case strings.Contains(host, "."):
		if clusterHost(host) {
			// <service>.<namespace>.svc… names the service itself.
			if app := t.serviceOf(strings.SplitN(host, ".", 2)[0], known); app != "" {
				return Peer{ID: app, Name: app, Kind: PeerService}, ""
			}
			return classifyPrivate(t.ws, host, port, info)
		}
		return classifyPublic(host, port, info), ""
	case strings.Contains(host, ":"):
		return classifyPublic(host, port, info), ""
	}
	// A single-word name (with or without a port) is how a traced or
	// browser-side application is named in the graph, or a Service's short
	// name; never a public host. One the spans know as a database is shown as
	// that, also when the graph names it by the database rather than an address.
	if info.System == "" {
		if at := t.addrs[t.dbAt[host]]; t.dbAt[host] != "" && at.System != "" {
			info = addrInfo{Port: at.Port, System: at.System, DBName: host, Rate: at.Rate}
		}
	}
	if kind := systemKind(info.System); kind != "" {
		return classifyPrivate(t.ws, host, port, info)
	}
	// Any other bare name may be a hostname, which a page never shows.
	return classifyPrivate(t.ws, host, port, info)
}

// resolveAll resolves every name, numbering unnamed endpoints of a kind by
// their sorted ids so the numbers do not move between pages.
func (t *peerTable) resolveAll(names []string, known map[string]bool, hints map[string]string) map[string]Peer {
	peers := map[string]Peer{}
	groupOf := map[string]string{}
	byGroup := map[string]map[string]bool{}
	for _, name := range names {
		if _, done := peers[name]; done {
			continue
		}
		peer, group := t.resolveOne(name, known, hints[name])
		peers[name] = peer
		if group != "" {
			groupOf[name] = group
			if byGroup[group] == nil {
				byGroup[group] = map[string]bool{}
			}
			byGroup[group][peer.ID] = true
		}
	}
	numbers := map[string]map[string]int{}
	for group, ids := range byGroup {
		merged := map[string]bool{}
		for _, id := range t.universe[group] {
			merged[id] = true
		}
		for id := range ids {
			merged[id] = true
		}
		list := make([]string, 0, len(merged))
		for id := range merged {
			list = append(list, id)
		}
		sort.Strings(list)
		numbers[group] = map[string]int{}
		for i, id := range list {
			numbers[group][id] = i + 1
		}
	}
	for name, group := range groupOf {
		peer := peers[name]
		peer.Name = peer.Name + " " + strconv.Itoa(numbers[group][peer.ID])
		peers[name] = peer
	}
	return peers
}

// knownServices is the set of names a page already lists as services.
func knownServices(overview *Overview) map[string]bool {
	known := map[string]bool{}
	if overview == nil {
		return known
	}
	for _, row := range overview.Services {
		known[row.Name] = true
	}
	return known
}

// --- merging ---

// resolveDependencies renames each row's peer, merging rows that resolve to
// the same peer: requests add, the error share is weighted by requests, the
// p95 is the worst and the trends add point by point.
func resolveDependencies(rows []DependencyRow, peers map[string]Peer) []DependencyRow {
	return resolveDependenciesVia(rows, peers, nil)
}

// resolveDependenciesVia is resolveDependencies where via renames some rows
// to a service reached through a public address (hairpin.go).
func resolveDependenciesVia(rows []DependencyRow, peers map[string]Peer, via map[string]Peer) []DependencyRow {
	type acc struct {
		row    DependencyRow
		failed float64
		rps    float64
		rpsAt  map[int64]float64
		failAt map[int64]float64
		p95At  map[int64]float64
		hasRPS bool
	}
	byID := map[string]*acc{}
	order := []string{}
	for _, row := range rows {
		peer, ok := peers[row.Service]
		if !ok {
			peer = Peer{ID: row.Service, Name: row.Service, Kind: PeerExternal}
		}
		hairpin := false
		if hp, ok := via[row.Service]; ok {
			peer, hairpin = hp, true
		}
		a := byID[peer.ID]
		if a == nil {
			a = &acc{row: DependencyRow{ID: peer.ID, Service: peer.Name, Kind: peer.Kind, System: peer.System}, rpsAt: map[int64]float64{}, failAt: map[int64]float64{}, p95At: map[int64]float64{}}
			byID[peer.ID] = a
			order = append(order, peer.ID)
		}
		if hairpin && a.row.Via == "" {
			a.row.Via = viaOf(row.Service)
		}
		if row.RPS != nil {
			a.hasRPS = true
			a.rps += *row.RPS
			if row.ErrorPct != nil {
				a.failed += *row.RPS * *row.ErrorPct / 100
			}
		}
		if row.P95Ms != nil && (a.row.P95Ms == nil || *row.P95Ms > *a.row.P95Ms) {
			a.row.P95Ms = row.P95Ms
		}
		errAt := map[int64]float64{}
		for _, p := range row.ErrTrend {
			errAt[p.T] = p.V
		}
		for _, p := range row.RPSTrend {
			a.rpsAt[p.T] += p.V
			a.failAt[p.T] += p.V * errAt[p.T] / 100
		}
		for _, p := range row.P95Trend {
			if p.V > a.p95At[p.T] {
				a.p95At[p.T] = p.V
			}
		}
	}
	out := make([]DependencyRow, 0, len(order))
	for _, id := range order {
		a := byID[id]
		row := a.row
		if a.hasRPS {
			row.RPS = number(a.rps)
		}
		if a.rps > 0 {
			row.ErrorPct = number(100 * a.failed / a.rps)
		}
		row.RPSTrend, row.ErrTrend, row.P95Trend = []Point{}, []Point{}, []Point{}
		for t, v := range a.rpsAt {
			row.RPSTrend = append(row.RPSTrend, Point{T: t, V: v})
		}
		sort.Slice(row.RPSTrend, func(i, j int) bool { return row.RPSTrend[i].T < row.RPSTrend[j].T })
		for _, p := range row.RPSTrend {
			if p.V > 0 {
				row.ErrTrend = append(row.ErrTrend, Point{T: p.T, V: 100 * a.failAt[p.T] / p.V})
			}
		}
		for t, v := range a.p95At {
			row.P95Trend = append(row.P95Trend, Point{T: t, V: v})
		}
		sort.Slice(row.P95Trend, func(i, j int) bool { return row.P95Trend[i].T < row.P95Trend[j].T })
		out = append(out, row)
	}
	sort.Slice(out, func(i, j int) bool {
		if out[i].Service != out[j].Service {
			return out[i].Service < out[j].Service
		}
		return out[i].ID < out[j].ID
	})
	return out
}

// resolvePeerRows is what the service page and Linked panel call: it reads
// the resolver (a failed read falls back to port classification) and renames
// the rows. The first list holds client's own calls, so a call of client's
// that went out through a public address and back into the workspace is
// named by the service that answered it; client "" skips that.
func (s *Service) resolvePeerRows(ctx context.Context, w Workspace, r Range, known map[string]bool, client string, rows ...[]DependencyRow) [][]DependencyRow {
	table, _ := s.peerResolver(ctx, w, r)
	names := []string{}
	hints := map[string]string{}
	for _, list := range rows {
		for _, row := range list {
			names = append(names, row.Service)
			hints[row.Service] = row.Kind
		}
	}
	peers := table.resolveAll(names, known, hints)
	out := make([][]DependencyRow, len(rows))
	for i, list := range rows {
		var via map[string]Peer
		if i == 0 && client != "" {
			for _, row := range list {
				if peers[row.Service].Kind == PeerService {
					continue
				}
				if hp, ok := table.hairpin(client, row.Service); ok {
					if via == nil {
						via = map[string]Peer{}
					}
					via[row.Service] = hp
				}
			}
		}
		out[i] = resolveDependenciesVia(list, peers, via)
	}
	return out
}
