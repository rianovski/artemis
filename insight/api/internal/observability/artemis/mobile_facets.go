package artemis

import (
	"context"
	"fmt"
	"regexp"
	"sort"
	"strings"
	"sync"
)

// Phase M1: the Mobile filter's facets, each value with the sessions that
// have it under the current filter, counted over the whole range like
// mobile-counts. A facet's key is the search key that filters it.

// MobileFacetValue is one value and how many sessions (or events) have it.
type MobileFacetValue struct {
	Value string `json:"value"`
	Count int    `json:"count"`
}

// MobileFacet is one facet. Measure says what Count is: "sessions", or
// "events" when the store had too many sessions to count them per value.
type MobileFacet struct {
	Key     string             `json:"key"`
	Label   string             `json:"label"`
	Measure string             `json:"measure"`
	Values  []MobileFacetValue `json:"values"`
	Custom  bool               `json:"custom,omitempty"`
	Flag    bool               `json:"flag,omitempty"`
}

// MobileFacets is what mobile-facets answers.
type MobileFacets struct {
	Workspace Workspace     `json:"workspace"`
	Range     string        `json:"range"`
	Facets    []MobileFacet `json:"facets"`
}

// mobileFacetList is the fixed facets, in the order the page lists them.
var mobileFacetList = []struct{ key, label string }{
	{"env", "Environment"}, {"version", "Version"}, {"os", "OS"}, {"os.version", "OS version"},
	{"country", "Country"}, {"city", "City"}, {"device.type", "Device type"}, {"manufacturer", "Manufacturer"},
	{"model", "Model"}, {"network", "Network"}, {"carrier", "Carrier"}, {"install_source", "Installed from"},
	{"screen", "Screen"}, {"user.role", "User role"}, {"user.name", "User name"}, {"user.email", "User email"}, {"user.id", "User id"},
}

const (
	mobileFacetValues     = 20
	mobileFacetCustomMax  = 12
	mobileFacetSampleRows = 500
)

var (
	mobileCustomField = regexp.MustCompile(`(?:^|\s)custom_([A-Za-z0-9_]{1,48})=`)
	mobileFlagField   = regexp.MustCompile(`(?:^|\s)(?:custom_)?flag_([A-Za-z0-9_]{1,48})=`)
)

// MobileFacetsOf counts each facet's top values under the filter.
func (s *Service) MobileFacetsOf(ctx context.Context, w Workspace, r Range, f RumFilter) (*MobileFacets, error) {
	if err := f.Validate(); err != nil {
		return nil, err
	}
	search, err := ParseMobileSearch(f.Search)
	if err != nil {
		return nil, err
	}
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	key := fmt.Sprintf("mobile-facets|%s|%s|%q|%q", w.Key(), r.Key, f.App, f.Search)
	// One facet count is a LogQL query over the whole range, tens of seconds
	// over 7 days: shared keeps the answer as long as a trace facet's and
	// serves it while a newer one is read.
	value, err := s.sharedLogStore(ctx, key, r, func(ctx context.Context) (any, error) { return s.mobileFacetsRead(ctx, w, r, f, search) })
	if err != nil {
		return nil, err
	}
	return value.(*MobileFacets), nil
}

// mobileFacetsRead counts the facets in the log store.
func (s *Service) mobileFacetsRead(ctx context.Context, w Workspace, r Range, f RumFilter, search MobileSearch) (*MobileFacets, error) {
	end := s.endOf(r)
	search = s.MobileSessionScope(ctx, w, f.App, search, s.mobileScopeFrom(end, r.Duration), end)
	span := r.Duration
	if span > mobileLogRetention {
		span = mobileLogRetention
	}
	m := mobileQueries{sel: mobileSelector(w, f.App), q: search}

	// The app's own attributes are whatever its lines carry: read their names
	// from the newest lines (LogQL cannot list a parser's fields).
	facets := []MobileFacet{}
	for _, one := range mobileFacetList {
		facets = append(facets, MobileFacet{Key: one.key, Label: one.label})
	}
	streams, err := s.lt.LokiStreams(ctx, m.lines(""), end.Add(-span), end, mobileFacetSampleRows)
	if err != nil {
		return nil, err
	}
	custom, flags := map[string]bool{}, map[string]bool{}
	for _, stream := range streams {
		for _, line := range stream.Lines {
			text := line.Line
			_, text = mobileLegacy(logfmtValue(text, "kind"), text)
			for _, match := range mobileCustomField.FindAllStringSubmatch(text, -1) {
				if !strings.HasPrefix(match[1], "flag_") {
					custom[match[1]] = true
				}
			}
			for _, match := range mobileFlagField.FindAllStringSubmatch(text, -1) {
				flags[match[1]] = true
			}
		}
	}
	names := make([]string, 0, len(custom))
	for name := range custom {
		names = append(names, name)
	}
	sort.Strings(names)
	if len(names) > mobileFacetCustomMax {
		names = names[:mobileFacetCustomMax]
	}
	for _, name := range names {
		facets = append(facets, MobileFacet{Key: "custom." + name, Label: attributeTitle(name), Custom: true})
	}
	for _, name := range sortedCapped(flags, mobileFacetCustomMax) {
		facets = append(facets, MobileFacet{Key: "flag." + name, Label: "Flag " + name, Flag: true})
	}

	win := logqlDuration(span)
	var mu sync.Mutex
	jobs := make([]func(context.Context) error, 0, len(facets))
	for i := range facets {
		i := i
		fields, _ := mobileFieldsOf(facets[i].Key)
		field := fields[0]
		jobs = append(jobs, func(ctx context.Context) error {
			sessions := fmt.Sprintf(`topk(%d, count by (%s) (sum by (%s, session_id) (count_over_time(%s | %s!="" | session_id!="" [%s]))))`,
				mobileFacetValues, field, field, m.lines("", field, "session_id"), field, win)
			measure := "sessions"
			rows, err := s.lt.LokiVector(ctx, sessions, end)
			if err != nil && isSeriesLimit(err) {
				measure = "events"
				rows, err = s.lt.LokiVector(ctx, fmt.Sprintf(`topk(%d, sum by (%s) (count_over_time(%s | %s!="" [%s])))`,
					mobileFacetValues, field, m.lines("", field), field, win), end)
			}
			if err != nil {
				return err
			}
			values := []MobileFacetValue{}
			for _, row := range rows {
				if v := row.Labels[field]; v != "" {
					values = append(values, MobileFacetValue{Value: v, Count: int(row.Value)})
				}
			}
			sort.Slice(values, func(a, b int) bool {
				if values[a].Count != values[b].Count {
					return values[a].Count > values[b].Count
				}
				return values[a].Value < values[b].Value
			})
			mu.Lock()
			facets[i].Values, facets[i].Measure = values, measure
			mu.Unlock()
			return nil
		})
	}
	if err := mobileJobs(ctx, jobs); err != nil {
		return nil, err
	}
	// A facet nothing carries is left out, except the ones always worth a place.
	out := &MobileFacets{Workspace: w, Range: r.Key, Facets: []MobileFacet{}}
	for _, facet := range facets {
		if len(facet.Values) > 0 || facet.Key == "version" || facet.Key == "os" {
			out.Facets = append(out.Facets, facet)
		}
	}
	return out, nil
}

// attributeTitle names an app's attribute for the page: team_code → Team code.
func attributeTitle(name string) string {
	words := strings.TrimSpace(strings.ReplaceAll(name, "_", " "))
	if words == "" {
		return name
	}
	return strings.ToUpper(words[:1]) + words[1:]
}

// sortedCapped is a set's names in order, at most max of them.
func sortedCapped(set map[string]bool, max int) []string {
	names := make([]string, 0, len(set))
	for name := range set {
		names = append(names, name)
	}
	sort.Strings(names)
	if len(names) > max {
		names = names[:max]
	}
	return names
}
