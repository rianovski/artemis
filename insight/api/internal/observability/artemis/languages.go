package artemis

import (
	"context"
	"path"
	"regexp"
	"strings"
	"time"
)

// Each service's language, the way Datadog's service list shows a language
// mark: read from the OpenTelemetry SDK's telemetry.sdk.language on recent
// spans. One sampled search covers the busy services; what each search finds
// is kept, so quieter services fill in over the next reads.

const (
	languagesFresh = 10 * time.Minute
	// languagesWait bounds the background search; languagesRetry is when a
	// failed one is tried again.
	languagesWait   = 20 * time.Second
	languagesRetry  = time.Minute
	languagesTraces = 300
)

type languageEntry struct {
	at    time.Time
	langs map[string]string
}

func languagesQuery(w Workspace) string {
	return "{ " + traceQLWorkspace(w) + ` && resource.telemetry.sdk.language =~ ".+" } | select(resource.service.name, resource.telemetry.sdk.language)`
}

// serviceLanguages maps service name to language. It never waits on the
// trace store: it answers what is known and, once that is older than
// languagesFresh, starts one search in the background whose result the next
// read shows. The search used to run in the request with a 3 s limit; on
// DemoShop it always ran out, kept nothing, and so held every Service
// Directory read (and every page that asks for it) 3 s (2026-12-10).
func (s *Service) serviceLanguages(ctx context.Context, w Workspace) map[string]string {
	known, _ := s.languagesRefresh(ctx, w)
	return known
}

// languagesRefresh returns what is known and the search under way for w, if
// the answer is no longer fresh (nil when it is, or with no trace store).
func (s *Service) languagesRefresh(ctx context.Context, w Workspace) (map[string]string, *sharedCall) {
	key := "languages|" + w.Key()
	s.mu.Lock()
	defer s.mu.Unlock()
	known, _ := s.cache[key].value.(languageEntry)
	if s.lt == nil || (!known.at.IsZero() && s.now().Sub(known.at) < languagesFresh) {
		return known.langs, nil
	}
	if s.inflight == nil {
		s.inflight = map[string]*sharedCall{}
	}
	call := s.startShared(ctx, "languages-search|"+w.Key(), languagesFresh, func(ctx context.Context) (any, error) {
		return nil, s.searchLanguages(ctx, w)
	})
	return known.langs, call
}

// searchLanguages reads the languages of recent spans and adds them to what
// was known. A failed search keeps what was known and is tried again after
// languagesRetry, not on every read.
func (s *Service) searchLanguages(ctx context.Context, w Workspace) error {
	key := "languages|" + w.Key()
	ctx, cancel := context.WithTimeout(ctx, languagesWait)
	defer cancel()
	end := s.now()
	found, err := s.lt.TempoSearch(ctx, languagesQuery(w), end.Add(-time.Hour), end, languagesTraces)
	s.mu.Lock()
	defer s.mu.Unlock()
	known, _ := s.cache[key].value.(languageEntry)
	now := s.now()
	if err != nil {
		s.store(key, cacheEntry{at: now, value: languageEntry{at: now.Add(languagesRetry - languagesFresh), langs: known.langs}, ttl: languagesFresh, keep: 6 * time.Hour})
		return err
	}
	langs := map[string]string{}
	for name, lang := range known.langs {
		langs[name] = lang
	}
	for _, t := range found {
		for _, attrs := range t.spanAttrs {
			if name, lang := attrs["service.name"], attrs["telemetry.sdk.language"]; name != "" && lang != "" {
				langs[name] = lang
			}
		}
	}
	s.store(key, cacheEntry{at: now, value: languageEntry{at: now, langs: langs}, ttl: languagesFresh, keep: 6 * time.Hour})
	return nil
}

// ServiceDirectory is the overview the Service Directory page shows: each
// row with its language. Other readers of Overview skip the trace search.
func (s *Service) ServiceDirectory(ctx context.Context, w Workspace, r Range) (*Overview, error) {
	overview, err := s.Overview(ctx, w, r)
	if err != nil {
		return nil, err
	}
	languages := s.serviceLanguages(ctx, w)
	// The overview is shared through the cache: fill a copy.
	out := *overview
	// Never nil: a workspace without services (a mobile project has no APM) must send [] not null.
	out.Services = append(make([]ServiceRow, 0, len(overview.Services)), overview.Services...)
	missing := false
	for i := range out.Services {
		row := &out.Services[i]
		if lang := languages[row.Name]; lang != "" {
			row.Language = lang
		} else if row.Group != "" {
			row.Language = languages[row.Group]
		}
		missing = missing || row.Language == ""
	}
	// Most services send no SDK spans (the agent captures them from outside),
	// so their language comes from the runtime their pods run instead.
	if missing {
		// Not waited for: what the last read found is remembered for hours.
		if procs, ok := s.sharedNoWait(ctx, "directory-processes|"+w.Key(), directoryProcessesRange, func(ctx context.Context) (any, error) { return s.Processes(ctx, w, "") }); ok {
			fillRuntimeLanguages(out.Services, procs.(*Processes).Processes)
		}
		s.rememberRuntimeLanguages(w, out.Services, languages)
	}
	return &out, nil
}

// runtimeLanguagesKeep is how long a language read from a pod's process is
// remembered. The agent leaves an idle process out of some reads; without
// this the service's mark came and went between page loads.
const runtimeLanguagesKeep = 6 * time.Hour

// directoryProcessesRange gives the Service Directory's process read a
// freshness of 30 s (traceFreshFor of 6 h).
var directoryProcessesRange = Range{Key: "directory-processes", Duration: 6 * time.Hour}

type runtimeLanguage struct {
	lang string
	at   time.Time
}

// rememberRuntimeLanguages keeps what this read found from processes and
// fills each row still without a language from what an earlier read found.
// spanLangs are the SDK's answers; a row named there was not filled here.
func (s *Service) rememberRuntimeLanguages(w Workspace, rows []ServiceRow, spanLangs map[string]string) {
	key := "runtime-languages|" + w.Key()
	now := s.now()
	s.mu.Lock()
	defer s.mu.Unlock()
	old, _ := s.cache[key].value.(map[string]runtimeLanguage)
	known := make(map[string]runtimeLanguage, len(old))
	for name, r := range old {
		if now.Sub(r.at) < runtimeLanguagesKeep {
			known[name] = r
		}
	}
	for i := range rows {
		row := &rows[i]
		switch {
		case row.Language != "" && spanLangs[row.Name] == "" && (row.Group == "" || spanLangs[row.Group] == ""):
			known[row.Name] = runtimeLanguage{lang: row.Language, at: now}
		case row.Language == "":
			row.Language = known[row.Name].lang
		}
	}
	s.store(key, cacheEntry{at: now, value: known, ttl: runtimeLanguagesKeep, keep: runtimeLanguagesKeep})
}

// processLanguage names what a process runs: its language runtime in the
// SDK's words (telemetry.sdk.language), or for a well-known server not
// written for the app (nginx, Redis, MongoDB...) that server, so the service
// list can mark it too. "" when the binary does not say (an in-house Go or
// Rust binary is often just "/service").
func processLanguage(comm, command string) string {
	name := comm
	if first, _, _ := strings.Cut(strings.TrimSpace(command), " "); first != "" {
		name = path.Base(first)
	}
	// nginx and postgres rename their workers "nginx: worker process".
	name = strings.TrimSuffix(strings.ToLower(name), ":")
	switch {
	case name == "java":
		return "java"
	case name == "node" || name == "nodejs" || name == "next-server" || nodeLaunchers[name]:
		return "nodejs"
	case strings.HasPrefix(name, "python"), name == "gunicorn", name == "uvicorn", name == "granian", name == "celery", name == "searxng":
		return "python"
	case name == "dotnet":
		return "dotnet"
	case strings.HasPrefix(name, "php"):
		return "php"
	case goBinaries[name], strings.HasPrefix(name, "harbor_"):
		return "go"
	case servers[name] != "":
		return servers[name]
	}
	return ""
}

// nodeLaunchers start a Node.js process under their own name.
var nodeLaunchers = map[string]bool{"npm": true, "npx": true, "yarn": true, "pnpm": true, "bun": true, "pm2": true, "pm2-runtime": true}

// servers are well-known servers an app runs beside its own code, by binary.
var servers = map[string]string{
	"nginx": "nginx", "nginx-agent": "nginx", "openresty": "nginx",
	"redis-server": "redis", "redis-sentinel": "redis", "valkey-server": "redis", "valkey-sentinel": "redis",
	"postgres": "postgresql", "postmaster": "postgresql", "pgbouncer": "postgresql",
	"mongod": "mongodb", "mongos": "mongodb",
	"mysqld": "mysql", "mariadbd": "mysql",
	"haproxy": "haproxy", "envoy": "envoy", "memcached": "memcached",
	"beam.smp": "erlang", "inet_gethost": "erlang", "erl_child_setup": "erlang",
}

// goBinaries are well-known servers built in Go. A Go binary names only
// itself, so this list is the only way to tell from a process; an in-house Go
// service (often just "/service") stays unmarked until its SDK spans say "go".
// Sidecars (mongodb-agent beside mongod) stay off the list: when the main
// process misses a read, a listed sidecar would mark the pod, and the mark is
// remembered for hours.
var goBinaries = map[string]bool{
	"prometheus": true, "alertmanager": true, "blackbox_exporter": true, "node_exporter": true, "node-exporter": true, "pushgateway": true,
	"grafana": true, "grafana-server": true, "loki": true, "tempo": true, "mimir": true, "thanos": true, "alloy": true, "promtail": true,
	"hydra": true, "kratos": true, "oathkeeper": true, "keto": true, "gitea": true, "minio": true, "traefik": true, "caddy": true,
	"etcd": true, "coredns": true, "consul": true, "vault": true, "nomad": true, "temporal-server": true, "nats-server": true,
	"mongodb-kubernetes-operator": true, "registry_do_not_use_gc": true,
	// kubebuilder names every operator binary "manager" (cnpg-cloudnative-pg).
	"manager": true,
}

// fillRuntimeLanguages sets the language of each row that has none from the
// busiest process in the row's pods (processes come busiest first). Only that
// busiest process speaks for its pod: a C++ server with a Go sidecar (mongod
// beside mongodb-agent) is not a Go service. A pod's row is found by podOwner.
func fillRuntimeLanguages(rows []ServiceRow, processes []ProcessRow) {
	type claim struct {
		row  int
		lang string
	}
	var exact, loose []claim
	seen := map[string]bool{}
	for _, p := range processes {
		if p.Pod == "" || seen[p.Namespace+"/"+p.Pod] {
			continue
		}
		seen[p.Namespace+"/"+p.Pod] = true
		lang := processLanguage(p.Name, p.Command)
		if lang == "" {
			continue
		}
		if row, isExact := podOwner(rows, p.Namespace, p.Pod); row >= 0 && isExact {
			exact = append(exact, claim{row, lang})
		} else if row >= 0 {
			loose = append(loose, claim{row, lang})
		}
	}
	// A pod named exactly for its row speaks before one that only shares the
	// row's prefix: hydra-postgresql-0 is not the hydra Deployment's pod.
	for _, c := range append(exact, loose...) {
		if rows[c.row].Language == "" {
			rows[c.row].Language = c.lang
		}
	}
}

// controllerSuffix is what a controller appends to a workload's name: a ReplicaSet
// hash and a random tail (Kubernetes draws both from consonants and digits),
// a random tail alone (DaemonSet, Job), or a StatefulSet ordinal.
var controllerSuffix = regexp.MustCompile(`^(?:[bcdfghjklmnpqrstvwxz2-9]{6,10}-)?[bcdfghjklmnpqrstvwxz2-9]{5}$|^\d+$`)

// podOwner is the row a pod belongs to in its namespace, and whether the
// match is exact. Exact: the pod is the row's name plus a controller suffix,
// or a release prefix, the row's name and the suffix (hydra-postgresql-0 for
// "postgresql"). Otherwise the row whose name, plus "-", is the longest
// prefix of the pod's name; -1 when none.
func podOwner(rows []ServiceRow, namespace, pod string) (int, bool) {
	best, bestExact := -1, false
	for i, row := range rows {
		if row.Namespace != namespace || row.Name == "" {
			continue
		}
		exact := false
		if rest, ok := strings.CutPrefix(pod, row.Name+"-"); ok && controllerSuffix.MatchString(rest) {
			exact = true
		} else if at := strings.Index(pod, "-"+row.Name+"-"); at > 0 && controllerSuffix.MatchString(pod[at+len(row.Name)+2:]) {
			exact = true
		} else if !strings.HasPrefix(pod, row.Name+"-") {
			continue
		}
		if best < 0 || (exact && !bestExact) || (exact == bestExact && len(row.Name) > len(rows[best].Name)) {
			best, bestExact = i, exact
		}
	}
	return best, bestExact
}
