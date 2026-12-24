package artemis

import (
	"context"
	"fmt"
	"log/slog"
	"net/netip"
	"regexp"
	"sort"
	"strings"
	"time"
)

// Security › Signals › Attack path. A break-in is rarely one signal: it is a
// shell in a web app, then a login on a host, then a new user on a database,
// each listed on its own. This joins the targets that have evidence of a move
// between them, in the order things happened. Two targets with signals in the
// same hour and nothing else in common are never joined.

const (
	// siemPathGap is how long after the last signal on one target a first
	// signal on the next still counts as the same intrusion.
	siemPathGap = 24 * time.Hour
	// siemPathTargets bounds the connection query and the drawing.
	siemPathTargets = 40
)

// Evidence of a move, the strongest first.
const (
	SiemMoveLogin   = "login"   // the address of one target's pod or host is in the other's signals
	SiemMoveNode    = "node"    // the same, for the node the pod ran on
	SiemMoveMachine = "machine" // one machine seen as an Azure resource, a host or a database server
	SiemMoveSource  = "source"  // both were reached from the same internet address
	SiemMoveAccount = "account" // the same account shows up on both
	SiemMoveFlow    = "flow"    // one opens connections to the other
)

var siemMoveRank = map[string]int{SiemMoveLogin: 0, SiemMoveNode: 1, SiemMoveMachine: 2, SiemMoveSource: 3, SiemMoveAccount: 4, SiemMoveFlow: 5}

// sharedAccounts exist on every machine, so seeing one twice says nothing.
var sharedAccounts = map[string]bool{"": true, "-": true, "root": true, "admin": true, "administrator": true, "postgres": true, "mysql": true, "sa": true, "system": true,
	"oracle": true, "user": true, "test": true, "guest": true, "ubuntu": true, "ec2-user": true, "azureuser": true, "nobody": true, "unknown": true}

// SiemPathTarget is one workload, host or database on a path.
type SiemPathTarget struct {
	Key       string    `json:"key"`
	Kind      string    `json:"kind"` // workload, host, database, cloud
	Namespace string    `json:"namespace"`
	Name      string    `json:"name"`
	Severity  string    `json:"severity"`
	From      time.Time `json:"from"`
	To        time.Time `json:"to"`
	// Signals are ids, the earliest first.
	Signals []int64 `json:"signals"`
}

// SiemPathMove is why a target follows another.
type SiemPathMove struct {
	From     string    `json:"from"`
	To       string    `json:"to"`
	Evidence string    `json:"evidence"`
	Detail   string    `json:"detail"` // the address or account
	At       time.Time `json:"at"`
}

// SiemPath is one intrusion as far as the signals tell it.
type SiemPath struct {
	Severity string           `json:"severity"`
	From     time.Time        `json:"from"`
	To       time.Time        `json:"to"`
	Sources  []string         `json:"sources"` // internet addresses the first target's signals name
	Targets  []SiemPathTarget `json:"targets"`
	Moves    []SiemPathMove   `json:"moves"`
}

// SiemPaths is the Attack path view.
type SiemPaths struct {
	Workspace   Workspace    `json:"workspace"`
	Range       string       `json:"range"`
	GeneratedAt time.Time    `json:"generated_at"`
	Paths       []SiemPath   `json:"paths"`
	Signals     []SiemSignal `json:"signals"` // those on a path
	// Alone counts the targets with signals and no evidence of a move.
	Alone int `json:"alone"`
	// Missing names the evidence that could not be read: "addresses", "connections".
	Missing []string `json:"missing"`
	// Cut: more targets had signals than are compared.
	Cut bool `json:"cut"`
}

// siemPathFacts is what the metrics add to the signals.
type siemPathFacts struct {
	pods  map[string][]string // address → "namespace/workload"
	nodes map[string]string   // address → node
	hosts map[string]string   // address → the one host outside Kubernetes that has it
	flows map[[2]string]bool  // "namespace/workload" pairs, client first
}

type siemPathGroup struct {
	SiemPathTarget
	signals []SiemSignal
}

func siemPathKey(namespace, workload string) string { return namespace + "/" + workload }

// siemPathGroups are the targets of the signals that may belong to an
// intrusion: not those closed as harmless, nor the ones about the cluster.
func siemPathGroups(signals []SiemSignal) []*siemPathGroup {
	byKey := map[string]*siemPathGroup{}
	for _, s := range signals {
		if s.Status == "closed" && s.Resolution != "true_positive" {
			continue
		}
		if s.Namespace == "" && (strings.HasPrefix(s.Rule, "SP-") || strings.HasPrefix(s.Rule, "SE-")) {
			continue
		}
		database := strings.HasPrefix(s.Rule, "SD-")
		key := siemPathKey(s.Namespace, s.Workload)
		if database {
			key = "db:" + key
		}
		g := byKey[key]
		if g == nil {
			g = &siemPathGroup{SiemPathTarget: SiemPathTarget{Key: key, Kind: "workload", Namespace: s.Namespace, Name: s.Workload, Severity: s.Severity, From: s.FirstSeen, To: s.LastSeen}}
			if database {
				g.Kind = "database"
			} else if strings.HasPrefix(s.Rule, "SC-") {
				g.Kind = "cloud"
			} else if s.Namespace == "" {
				g.Kind = "host"
			}
			byKey[key] = g
		}
		g.signals = append(g.signals, s)
		if siemSeverities[s.Severity] < siemSeverities[g.Severity] {
			g.Severity = s.Severity
		}
		if s.FirstSeen.Before(g.From) {
			g.From = s.FirstSeen
		}
		if s.LastSeen.After(g.To) {
			g.To = s.LastSeen
		}
	}
	out := make([]*siemPathGroup, 0, len(byKey))
	for _, g := range byKey {
		sort.Slice(g.signals, func(i, j int) bool {
			a, b := g.signals[i], g.signals[j]
			if !a.FirstSeen.Equal(b.FirstSeen) {
				return a.FirstSeen.Before(b.FirstSeen)
			}
			return a.ID < b.ID
		})
		for _, s := range g.signals {
			g.Signals = append(g.Signals, s.ID)
		}
		out = append(out, g)
	}
	sort.Slice(out, func(i, j int) bool {
		if !out[i].From.Equal(out[j].From) {
			return out[i].From.Before(out[j].From)
		}
		return out[i].Key < out[j].Key
	})
	return out
}

func internetAddress(s string) bool {
	ip, err := netip.ParseAddr(s)
	return err == nil && ip.IsGlobalUnicast() && !ip.IsPrivate()
}

// siemMove is the strongest evidence that an intruder on a went to b, which
// had its first signal later.
func siemMove(a, b *siemPathGroup, facts siemPathFacts) (SiemPathMove, bool) {
	best, found := SiemPathMove{}, false
	add := func(evidence, detail string, at time.Time) {
		if at.Before(a.From) || at.After(a.To.Add(siemPathGap)) {
			return
		}
		if !found || siemMoveRank[evidence] < siemMoveRank[best.Evidence] {
			best, found = SiemPathMove{From: a.Key, To: b.Key, Evidence: evidence, Detail: detail, At: at}, true
		}
	}
	sources, accounts, nodes := map[string]bool{}, map[string]bool{}, map[string]bool{}
	for _, s := range a.signals {
		for _, ip := range s.Entities.IPs {
			if internetAddress(ip.Name) {
				sources[ip.Name] = true
			}
		}
		for _, u := range s.Entities.Users {
			if name := strings.ToLower(accountName(u.Name)); !sharedAccounts[name] {
				accounts[name] = true
			}
		}
		if a.Kind == "workload" {
			for _, n := range s.Entities.Nodes {
				nodes[n.Name] = true
			}
		}
	}
	for _, s := range b.signals {
		for _, ip := range s.Entities.IPs {
			if a.Kind == "host" && facts.hosts[ip.Name] == a.Name {
				add(SiemMoveLogin, ip.Name, s.FirstSeen)
			}
			if a.Kind == "workload" {
				for _, pod := range facts.pods[ip.Name] {
					if pod == siemPathKey(a.Namespace, a.Name) {
						add(SiemMoveLogin, ip.Name, s.FirstSeen)
					}
				}
				if node := facts.nodes[ip.Name]; node != "" && nodes[node] {
					add(SiemMoveNode, ip.Name, s.FirstSeen)
				}
			}
			if sources[ip.Name] {
				add(SiemMoveSource, ip.Name, s.FirstSeen)
			}
		}
		for _, u := range s.Entities.Users {
			if accounts[strings.ToLower(accountName(u.Name))] {
				add(SiemMoveAccount, u.Name, s.FirstSeen)
			}
		}
	}
	if siemSameMachine(a, b, facts) {
		add(SiemMoveMachine, b.Name, b.From)
	}
	if a.Kind == "workload" && b.Kind == "workload" && facts.flows[[2]string{siemPathKey(a.Namespace, a.Name), siemPathKey(b.Namespace, b.Name)}] {
		add(SiemMoveFlow, "", b.From)
	}
	return best, found
}

// siemSameMachine: an Azure resource, a host and a database server are one
// machine when they share a name, or when the database is reached at the
// host's address.
func siemSameMachine(a, b *siemPathGroup, facts siemPathFacts) bool {
	if a.Kind == b.Kind || a.Kind == "workload" || b.Kind == "workload" {
		return false
	}
	return strings.EqualFold(siemMachine(a, facts), siemMachine(b, facts))
}

func siemMachine(g *siemPathGroup, facts siemPathFacts) string {
	if g.Kind == "database" {
		if host := facts.hosts[g.Name]; host != "" {
			return host
		}
	}
	return g.Name
}

// siemPathsOf joins targets into paths. A target has one way in, the move
// with the strongest evidence and of equals the latest target before it, so a
// path reads as a tree from where it began.
func siemPathsOf(groups []*siemPathGroup, facts siemPathFacts) (paths []SiemPath, onPath []SiemSignal, alone int) {
	root := make([]int, len(groups))
	members, moves := map[int][]int{}, map[int][]SiemPathMove{}
	for i, b := range groups {
		root[i] = i
		var best SiemPathMove
		from := -1
		for j, a := range groups[:i] {
			if !a.From.Before(b.From) {
				continue
			}
			if move, ok := siemMove(a, b, facts); ok && (from < 0 || siemMoveRank[move.Evidence] <= siemMoveRank[best.Evidence]) {
				best, from = move, j
			}
		}
		if from >= 0 {
			root[i] = root[from]
			moves[root[i]] = append(moves[root[i]], best)
		}
		members[root[i]] = append(members[root[i]], i)
	}
	paths, onPath = []SiemPath{}, []SiemSignal{}
	for i := range groups {
		if root[i] != i {
			continue
		}
		if len(members[i]) < 2 {
			alone++
			continue
		}
		p := SiemPath{Severity: groups[i].Severity, From: groups[i].From, To: groups[i].To, Sources: []string{}, Moves: moves[i]}
		seen := map[string]bool{}
		for _, s := range groups[i].signals {
			for _, ip := range s.Entities.IPs {
				if internetAddress(ip.Name) && !seen[ip.Name] && len(p.Sources) < 5 {
					seen[ip.Name] = true
					p.Sources = append(p.Sources, ip.Name)
				}
			}
		}
		for _, m := range members[i] {
			g := groups[m]
			p.Targets = append(p.Targets, g.SiemPathTarget)
			onPath = append(onPath, g.signals...)
			if siemSeverities[g.Severity] < siemSeverities[p.Severity] {
				p.Severity = g.Severity
			}
			if g.To.After(p.To) {
				p.To = g.To
			}
		}
		paths = append(paths, p)
	}
	// The worst first, then the one with the newest signal.
	sort.SliceStable(paths, func(i, j int) bool {
		if a, b := siemSeverities[paths[i].Severity], siemSeverities[paths[j].Severity]; a != b {
			return a < b
		}
		return paths[i].To.After(paths[j].To)
	})
	return paths, onPath, alone
}

// SiemPaths joins the signals into paths. Evidence that cannot be read is
// named in Missing; the paths the rest shows are still returned.
func (s *Service) SiemPaths(ctx context.Context, w Workspace, r Range, signals []SiemSignal) *SiemPaths {
	groups := siemPathGroups(signals)
	out := &SiemPaths{Workspace: w, Range: r.Key, GeneratedAt: s.now().UTC(), Missing: []string{}}
	if len(groups) > siemPathTargets {
		// The worst and newest are the ones worth joining.
		out.Cut = true
		sort.SliceStable(groups, func(i, j int) bool {
			if a, b := siemSeverities[groups[i].Severity], siemSeverities[groups[j].Severity]; a != b {
				return a < b
			}
			return groups[i].To.After(groups[j].To)
		})
		groups = groups[:siemPathTargets]
		sort.SliceStable(groups, func(i, j int) bool { return groups[i].From.Before(groups[j].From) })
	}
	facts := siemPathFacts{}
	if len(groups) > 1 {
		var err error
		if facts, err = s.siemPathAddresses(ctx, w, r, groups); err != nil {
			slog.Default().WarnContext(ctx, "observability: attack path addresses", slog.String("cause", err.Error()))
			out.Missing = append(out.Missing, "addresses")
		}
		if facts.flows, err = s.siemPathFlows(ctx, w, r, groups); err != nil {
			slog.Default().WarnContext(ctx, "observability: attack path connections", slog.String("cause", err.Error()))
			out.Missing = append(out.Missing, "connections")
		}
	}
	out.Paths, out.Signals, out.Alone = siemPathsOf(groups, facts)
	return out
}

// siemPathAddresses finds which pods and nodes had the private addresses the
// signals name.
func (s *Service) siemPathAddresses(ctx context.Context, w Workspace, r Range, groups []*siemPathGroup) (siemPathFacts, error) {
	facts := siemPathFacts{pods: map[string][]string{}, nodes: map[string]string{}, hosts: map[string]string{}}
	seen, list := map[string]bool{}, []string{}
	want := func(name string) {
		addr, err := netip.ParseAddr(name)
		if err == nil && !addr.IsLoopback() && !seen[name] {
			seen[name] = true
			list = append(list, regexp.QuoteMeta(name))
		}
	}
	for _, g := range groups {
		if g.Kind == "database" {
			want(g.Name)
		}
		for _, one := range g.signals {
			for _, ip := range one.Entities.IPs {
				want(ip.Name)
			}
		}
	}
	if len(list) == 0 {
		return facts, nil
	}
	sort.Strings(list)
	addresses := quote(strings.Join(list, "|"))
	rctx, cancel := readCtx(ctx)
	defer cancel()
	at, window := s.endOf(r), promDuration(min(r.Duration, eventRetention))
	pods, err := s.q.Query(rctx, fmt.Sprintf(`group by (namespace, pod, pod_ip) (last_over_time(kube_pod_info{cluster=%s,pod_ip=~%s}[%s]))`, quote(w.Cluster), addresses, window), at)
	if err != nil {
		return facts, err
	}
	for _, p := range pods {
		ip := p.Labels["pod_ip"]
		facts.pods[ip] = append(facts.pods[ip], siemPathKey(p.Labels["namespace"], podWorkloadName(p.Labels["pod"])))
	}
	nodes, err := s.q.Query(rctx, fmt.Sprintf(`group by (node, internal_ip) (last_over_time(kube_node_info{cluster=%s,internal_ip=~%s}[%s]))`, quote(w.Cluster), addresses, window), at)
	if err != nil {
		return facts, err
	}
	for _, n := range nodes {
		facts.nodes[n.Labels["internal_ip"]] = n.Labels["node"]
	}
	hosts, err := s.q.Query(rctx, fmt.Sprintf(`group by (node, address) (last_over_time(artemis_host_address{cluster=%s,address=~%s}[%s]))`, quote(w.Cluster), addresses, window), at)
	if err != nil {
		return facts, err
	}
	shared := map[string]bool{}
	for _, h := range hosts {
		// Every Docker host has 172.17.0.1: an address of two says nothing.
		ip, node := h.Labels["address"], h.Labels["node"]
		if other, ok := facts.hosts[ip]; ok && other != node {
			shared[ip] = true
		}
		facts.hosts[ip] = node
	}
	for ip := range shared {
		delete(facts.hosts, ip)
	}
	return facts, nil
}

// siemPathFlows are the connections between the workloads with signals.
func (s *Service) siemPathFlows(ctx context.Context, w Workspace, r Range, groups []*siemPathGroup) (map[[2]string]bool, error) {
	wanted, list := map[string]bool{}, []string{}
	for _, g := range groups {
		if g.Kind == "workload" {
			wanted[g.Key] = true
			list = append(list, regexp.QuoteMeta(g.Key))
		}
	}
	out := map[[2]string]bool{}
	if len(list) < 2 {
		return out, nil
	}
	sort.Strings(list)
	rctx, cancel := readCtx(ctx)
	defer cancel()
	// Either end may be the one the agent saw; the far end of a connection to
	// a service is the service's name, which is usually its workload's.
	names := strings.Join(list, "|")
	samples, err := s.q.Query(rctx, fmt.Sprintf(`group by (src_pod, remote_pod, remote_service, role) (last_over_time(unified_pixie_conn_active{cluster=%s,src_pod=~%s}[%s]))`,
		quote(w.Cluster), quote("(?:"+names+")(?:-.*)?"), promDuration(min(r.Duration, eventRetention))), s.endOf(r))
	if err != nil {
		return out, err
	}
	workload := func(pod string) string {
		ns, name, ok := strings.Cut(pod, "/")
		if !ok {
			return ""
		}
		return siemPathKey(ns, podWorkloadName(name))
	}
	for _, one := range samples {
		local, remote := workload(one.Labels["src_pod"]), workload(one.Labels["remote_pod"])
		if remote == "" {
			remote = one.Labels["remote_service"]
		}
		if !wanted[local] || !wanted[remote] || local == remote {
			continue
		}
		if one.Labels["role"] == "server" {
			local, remote = remote, local
		}
		out[[2]string{local, remote}] = true
	}
	return out, nil
}
