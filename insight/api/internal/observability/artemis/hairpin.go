package artemis

import (
	"net"
	"strings"
)

// Hairpins (2026-11-11). A server-rendered front end often calls its own
// public hostname (https://app.example.co.id/api/...), which goes out through
// a CDN or the corporate edge and comes back in through the cluster's own
// gateway. The client span then names only a public address, and the map drew
// an "Internet" box where the call really reached a service of the workspace.
//
// Agent 0.16.3 puts the request's Host (HTTP/1) or :authority (HTTP/2) on
// every span as artemis.http.host. A host that the workspace's own services
// answer on their server spans says where the client's call went: the calls a
// client made to one address are redirected to that service when the hosts
// they carried are answered by it. The hostnames never leave core-api; only
// the service they resolve to does.

// A gateway passes the Host on to whatever it proxies to, so a host is also
// answered by every service behind it. Those are recognised by the calls that
// reach them: a service that receives the host from another of the
// workspace's services (its client spans' address resolves to it) is behind
// that one. The host belongs to the service left at the front.
//
// Rules, so a shared address (a CDN fronts many sites) never redirects calls
// that went elsewhere.
const (
	// hairpinHostShare is the share of a host's requests at the front (the
	// services that answer it and receive it from no other workspace
	// service) one service must answer for the host to be that service's.
	hairpinHostShare = 0.9
	// hairpinCallShare is the share of a client's calls to an address whose
	// hosts must belong to one service.
	hairpinCallShare = 0.8
)

// HairpinVia marks an edge or dependency that went through a public address.
const HairpinVia = "public-address"

// viaOf is HairpinVia when a redirected call's address is public. A private
// address whose host a service answers (a cluster DNS name through an
// internal load balancer) is only renamed: it never left the network.
func viaOf(addr string) string {
	host, _ := splitHostPort(addr)
	ip := net.ParseIP(host)
	if ip == nil || !ip.IsGlobalUnicast() || ip.IsPrivate() {
		return ""
	}
	return HairpinVia
}

func hairpinServerTraceQL(w Workspace) string {
	return "{ " + traceQLWorkspace(w) + " && kind=server && span.artemis.http.host != nil } | rate() by (resource.service.name, span.artemis.http.host)"
}

func hairpinClientTraceQL(w Workspace) string {
	return "{ " + traceQLWorkspace(w) + " && kind=client && span.artemis.http.host != nil } | rate() by (resource.service.name, span.server.address, span.artemis.http.host)"
}

func seriesRate(se Series) float64 {
	total := 0.0
	for _, p := range se.Points {
		total += p.V
	}
	return total
}

// loadHairpins reads which hosts the workspace answers and which hosts its
// clients sent to each address. A cluster whose agents send no host gives two
// empty answers and no hairpins.
// applyHairpins names the services behind hosts from the server and client
// span rates (read beside the peer spans, in parallel).
func applyHairpins(t *peerTable, servers, clients []Series) {
	// Every service that answered a host is a service, whether or not its
	// pods are tagged yet.
	known := map[string]bool{}
	for _, se := range servers {
		if svc := spanLabel(se.Labels, "resource.service.name"); svc != "" {
			known[svc] = true
		}
	}
	t.hairpins = hairpinsOf(servers, clients, func(addr string) string {
		if p, _ := t.resolveOne(addr, known, ""); p.Kind == PeerService {
			return p.ID
		}
		return ""
	})
}

// hairpinsOf joins the two reads: client + "\x00" + address → the service
// that answered. resolve names the workspace service an address is, or "".
func hairpinsOf(servers, clients []Series, resolve func(addr string) string) map[string]string {
	answered := map[string]map[string]float64{}
	for _, se := range servers {
		host := normalHost(spanLabel(se.Labels, "span.artemis.http.host"))
		svc := spanLabel(se.Labels, "resource.service.name")
		if host == "" || svc == "" {
			continue
		}
		if answered[host] == nil {
			answered[host] = map[string]float64{}
		}
		answered[host][svc] += seriesRate(se)
	}
	// behind[host][svc]: svc receives host from another service that answers it.
	behind := map[string]map[string]bool{}
	for _, se := range clients {
		client := spanLabel(se.Labels, "resource.service.name")
		host := normalHost(spanLabel(se.Labels, "span.artemis.http.host"))
		if _, answers := answered[host][client]; !answers || resolve == nil {
			continue
		}
		if to := resolve(spanLabel(se.Labels, "span.server.address")); to != "" && to != client {
			if behind[host] == nil {
				behind[host] = map[string]bool{}
			}
			behind[host][to] = true
		}
	}
	owner := map[string]string{}
	for host, bySvc := range answered {
		total, best, bestRate := 0.0, "", 0.0
		for svc, rate := range bySvc {
			if behind[host][svc] {
				continue
			}
			total += rate
			if rate > bestRate || (rate == bestRate && svc < best) {
				best, bestRate = svc, rate
			}
		}
		if total > 0 && bestRate/total >= hairpinHostShare {
			owner[host] = best
		}
	}
	type acc struct {
		total float64
		by    map[string]float64
	}
	calls := map[string]*acc{}
	for _, se := range clients {
		client := spanLabel(se.Labels, "resource.service.name")
		addr := spanLabel(se.Labels, "span.server.address")
		host := normalHost(spanLabel(se.Labels, "span.artemis.http.host"))
		if client == "" || addr == "" || host == "" {
			continue
		}
		key := client + "\x00" + addr
		a := calls[key]
		if a == nil {
			a = &acc{by: map[string]float64{}}
			calls[key] = a
		}
		rate := seriesRate(se)
		a.total += rate
		if svc := owner[host]; svc != "" && svc != client {
			a.by[svc] += rate
		}
	}
	out := map[string]string{}
	for key, a := range calls {
		best, bestRate := "", 0.0
		for svc, rate := range a.by {
			if rate > bestRate || (rate == bestRate && svc < best) {
				best, bestRate = svc, rate
			}
		}
		if a.total > 0 && bestRate/a.total >= hairpinCallShare {
			out[key] = best
		}
	}
	return out
}

// normalHost is a Host value as a lower-case name without a port; anything
// that is not a plain hostname is "".
func normalHost(host string) string {
	h := strings.ToLower(strings.TrimSpace(host))
	if h == "" || h == "nil" {
		return ""
	}
	if i := strings.LastIndexByte(h, ':'); i > 0 && !strings.Contains(h[:i], ":") {
		h = h[:i]
	}
	h = strings.TrimSuffix(h, ".")
	if len(h) > 253 || !strings.Contains(h, ".") {
		return ""
	}
	for _, c := range h {
		if !(c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == '-' || c == '.') {
			return ""
		}
	}
	return h
}

// hairpin is the workspace service a client's calls to graph peer name went
// to through a public address, if the hosts say so.
func (t *peerTable) hairpin(client, name string) (Peer, bool) {
	if t == nil || len(t.hairpins) == 0 || client == "" {
		return Peer{}, false
	}
	svc := t.hairpins[client+"\x00"+name]
	if svc == "" {
		if host, _ := splitHostPort(name); host != name {
			svc = t.hairpins[client+"\x00"+host]
		}
	}
	if svc == "" {
		return Peer{}, false
	}
	return Peer{ID: svc, Name: svc, Kind: PeerService}, true
}
