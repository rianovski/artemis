package artemis

import (
	"context"
	"fmt"
	"regexp"
	"sort"
	"strings"
	"time"
)

// Program names for the Runtime table. The agent counts a pod's process
// events per workload without the program: a series per program would be too
// many. It also writes every start to its exec log with the program and the
// pod, so the table takes its counts from the metric and its names from the
// log. A container's own health checks (exec probes) are counted, not logged.
//
// The names are not part of the Security answer: that one is kept warm, read
// by the scorecards and the overview too, and stored in the database. A read
// of the log store may be none of these (shared.go, kept_answers.go).

const (
	// runtimeNamesFor bounds the log read to the end of the range: a normal
	// day of the busiest cluster is 2.1M lines, read in 2.8 s (2026-12-23).
	runtimeNamesFor     = 24 * time.Hour
	runtimeNamesTimeout = 15 * time.Second
	// runtimeNamesFresh is how long names stay fresh, over any range: what a
	// workload starts hardly changes while the page asks on every beat.
	runtimeNamesFresh = 5 * time.Minute
	// maxPrograms are named per workload, the ones started most: more than
	// any started in a day (36), since programName joins generated names.
	maxPrograms = 50
)

// RuntimePrograms names the programs behind the Runtime table's pod rows.
type RuntimePrograms struct {
	// WindowSeconds is how much of the range's end the names cover.
	WindowSeconds int                `json:"window_seconds"`
	Workloads     []WorkloadPrograms `json:"workloads"`
}

// WorkloadPrograms are the programs a workload started most, and how many
// others it started.
type WorkloadPrograms struct {
	Namespace string      `json:"namespace"`
	Workload  string      `json:"workload"`
	Programs  []NameCount `json:"programs"`
	More      int         `json:"more,omitempty"`
}

// RuntimePrograms names what the workloads in the Runtime table started in
// r, or in the last day of a longer one.
func (s *Service) RuntimePrograms(ctx context.Context, w Workspace, r Range) (*RuntimePrograms, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	sec, err := s.Security(ctx, w, r)
	if err != nil {
		return nil, err
	}
	names := r
	if names.Duration > runtimeNamesFor {
		names.Duration = runtimeNamesFor
		if names.End.IsZero() {
			// Every longer range that ends now reads the same day.
			names.Key = "24h"
		}
	}
	out := &RuntimePrograms{WindowSeconds: int(names.Duration.Seconds()), Workloads: []WorkloadPrograms{}}
	if len(podRows(sec.Runtime)) == 0 {
		return out, nil
	}
	value, err := s.sharedFresh(withoutWarming(ctx), "runtime-programs|"+w.Key()+"|"+names.Key, names, runtimeNamesFresh, logStoreStaleFor,
		func(ctx context.Context) (any, error) { return s.podPrograms(ctx, w, names) })
	if err != nil {
		return nil, err
	}
	out.Workloads = programsByWorkload(sec.Runtime, value.([]Sample))
	return out, nil
}

// podPrograms counts the program starts logged in the workspace's pods over
// r, by namespace, pod and program.
func (s *Service) podPrograms(ctx context.Context, w Workspace, r Range) ([]Sample, error) {
	ctx, cancel := context.WithTimeout(ctx, runtimeNamesTimeout)
	defer cancel()
	namespaces, err := s.workspaceNamespaces(ctx, w)
	if err != nil || len(namespaces) == 0 {
		return nil, err
	}
	quoted := make([]string, len(namespaces))
	for i, ns := range namespaces {
		quoted[i] = regexp.QuoteMeta(ns)
	}
	return s.lt.LokiVector(ctx, fmt.Sprintf(`sum by (namespace, pod, binary) (count_over_time({source="tetragon",cluster=%s,namespace=~%s} |= "event=process_exec" | logfmt pod, binary | __error__="" [%s]))`,
		quote(w.Cluster), quote(strings.Join(quoted, "|")), promDuration(r.Duration)), s.endOf(r))
}

// podNameSuffix is what a controller adds to its name for a pod: a
// ReplicaSet's hash or a CronJob's run (the minute it was due) and the pod's
// hash, a DaemonSet's or a Job's pod hash, a StatefulSet's ordinal.
// Kubernetes draws the letters from an alphabet without vowels, so
// "api-redis" is no pod of "api".
var podNameSuffix = regexp.MustCompile(`^-(?:(?:[bcdf4-9]{5,10}|\d{8,10})-[bcdfghjklmnpqrstvwxz2456789]{5}|[bcdfghjklmnpqrstvwxz2456789]{5}|\d+)$`)

// ownsPod says whether pod is one of workload's, by its name.
func ownsPod(workload, pod string) bool {
	rest, ok := strings.CutPrefix(pod, workload)
	return ok && workload != "" && (rest == "" || podNameSuffix.MatchString(rest))
}

// generatedPart is what a tool makes up in a path for one run: a UUID or a
// long number, as in "/tmp/yarn--1797763198302-0.2144/node".
var generatedPart = regexp.MustCompile(`[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}|\d{8,}(?:[-.]\d+)*`)

// programName gives every run of such a program one name:
// "/tmp/yarn--*/node".
func programName(path string) string { return generatedPart.ReplaceAllString(path, "*") }

// podRows are the rows of pods, by namespace.
func podRows(rows []RuntimeRow) map[string][]RuntimeRow {
	out := map[string][]RuntimeRow{}
	for _, row := range rows {
		if row.Namespace != "" && row.Workload != "" {
			out[row.Namespace] = append(out[row.Namespace], row)
		}
	}
	return out
}

// programsByWorkload is what each workload in rows started, from
// podPrograms' samples, in the order of rows. One with nothing logged is
// left out.
func programsByWorkload(rows []RuntimeRow, samples []Sample) []WorkloadPrograms {
	byNamespace := podRows(rows)
	for _, list := range byNamespace {
		// The longest name first: a pod of "api-7" with an ordinal could
		// also be one of "api".
		sort.SliceStable(list, func(a, b int) bool { return len(list[a].Workload) > len(list[b].Workload) })
	}
	started := map[[2]string]map[string]float64{}
	for _, sample := range samples {
		l := sample.Labels
		if l["binary"] == "" {
			continue
		}
		for _, row := range byNamespace[l["namespace"]] {
			if !ownsPod(row.Workload, l["pod"]) {
				continue
			}
			key := [2]string{row.Namespace, row.Workload}
			if started[key] == nil {
				started[key] = map[string]float64{}
			}
			started[key][programName(l["binary"])] += sample.Value
			break
		}
	}
	out := []WorkloadPrograms{}
	for _, row := range rows {
		key := [2]string{row.Namespace, row.Workload}
		programs := started[key]
		if len(programs) == 0 {
			continue
		}
		delete(started, key) // a workload is named once, however many rows it has
		named := WorkloadPrograms{Namespace: row.Namespace, Workload: row.Workload}
		for name, count := range programs {
			named.Programs = append(named.Programs, NameCount{Name: name, Count: count})
		}
		sort.Slice(named.Programs, func(a, b int) bool {
			if named.Programs[a].Count != named.Programs[b].Count {
				return named.Programs[a].Count > named.Programs[b].Count
			}
			return named.Programs[a].Name < named.Programs[b].Name
		})
		if len(named.Programs) > maxPrograms {
			named.More = len(named.Programs) - maxPrograms
			named.Programs = named.Programs[:maxPrograms]
		}
		out = append(out, named)
	}
	return out
}
