package artemis

import (
	"context"
	"errors"
	"fmt"
	"sort"
	"time"
)

// Web app monitors: what the people using a site see, judged per application
// over the last quarter of an hour of browser events.

const (
	webMonitorWindow = 15 * time.Minute
	// Fewer sessions or measurements than this say more about one visitor
	// than about the site.
	webMonitorMin = 20.0
)

// webAppName is the application a sample is about: the frontend a line names
// when one key serves several (app_component), else the service, as rumApp.
func webAppName(labels map[string]string) string {
	if c := labels["app_component"]; c != "" && ValidLabel(c) {
		return c
	}
	return labels["service_name"]
}

func webBase(w Workspace) string {
	return fmt.Sprintf(`{cluster=%s, project=%s, source="rum"} | kind!="replay"`, quote(w.Cluster), quote(w.Project))
}

// webSessions counts the sessions per application that have a line the filter
// keeps.
func webSessions(w Workspace, filter string) string {
	return fmt.Sprintf(`count by (service_name, app_component) (sum by (service_name, app_component, session_id) (count_over_time(%s%s [%s])))`, webBase(w), filter, promDuration(webMonitorWindow))
}

const (
	webAnySession     = ` | logfmt | __error__="" | session_id!=""`
	webErrorSession   = ` | kind="exception" | logfmt | __error__="" | session_id!=""`
	webFailingSession = ` | kind="event" | logfmt | event_data_http_response_status_code >= 500 or event_data_responseStatus >= 500 | __error__="" | session_id!=""`
)

// webRead reads one LogQL vector as a number per application; merge joins the
// samples of one application.
func webRead(ctx context.Context, s *Service, query string, merge func(a, b float64) float64) (map[string]float64, error) {
	samples, err := s.lt.LokiVector(ctx, query, s.now())
	if err != nil {
		return nil, err
	}
	out := map[string]float64{}
	for _, sample := range samples {
		app := webAppName(sample.Labels)
		if app == "" || number(sample.Value) == nil {
			continue
		}
		if had, ok := out[app]; ok {
			out[app] = merge(had, sample.Value)
		} else {
			out[app] = sample.Value
		}
	}
	return out, nil
}

func added(a, b float64) float64 { return a + b }

// webSamples is one sample per application with enough behind it, by name.
func webSamples(m Monitor, enough map[string]float64, value func(app string) (float64, bool)) []Sample {
	out := []Sample{}
	for app, n := range enough {
		if n < webMonitorMin || (m.Service != "" && app != m.Service) {
			continue
		}
		if v, ok := value(app); ok {
			out = append(out, Sample{Labels: map[string]string{"service_name": app}, Value: v})
		}
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Labels["service_name"] < out[j].Labels["service_name"] })
	return out
}

type monitorEval = func(ctx context.Context, s *Service, w Workspace, m Monitor) ([]Sample, error)

// webSessionShare is the percent of an application's sessions that have a
// line the filter keeps. An application without one reads 0, so its alert
// ends.
func webSessionShare(filter string) monitorEval {
	return func(ctx context.Context, s *Service, w Workspace, m Monitor) ([]Sample, error) {
		if s.lt == nil {
			return nil, errors.New("artemis: logs cannot be read")
		}
		all, err := webRead(ctx, s, webSessions(w, webAnySession), added)
		if err != nil || len(all) == 0 {
			return []Sample{}, err
		}
		hit, err := webRead(ctx, s, webSessions(w, filter), added)
		if err != nil {
			return nil, err
		}
		return webSamples(m, all, func(app string) (float64, bool) { return min(100, 100*hit[app]/all[app]), true }), nil
	}
}

func webVitals(w Workspace) string {
	return webBase(w) + ` | kind="measurement" | logfmt | type="web-vitals"`
}

// webVitalSeen counts the page loads per application that measured a vital;
// webVitalQuery is its 75th percentile.
func webVitalSeen(w Workspace, field string) string {
	return fmt.Sprintf(`sum by (service_name, app_component) (count_over_time(%s | %s!="" [%s]))`, webVitals(w), field, promDuration(webMonitorWindow))
}

func webVitalQuery(w Workspace, field string) string {
	return fmt.Sprintf(`quantile_over_time(0.75, %s | unwrap %s | __error__="" [%s]) by (service_name, app_component)`, webVitals(w), field, promDuration(webMonitorWindow))
}

// webVitalP75 is a Core Web Vital at the 75th percentile, as the page rates it.
func webVitalP75(field string) monitorEval {
	return func(ctx context.Context, s *Service, w Workspace, m Monitor) ([]Sample, error) {
		if s.lt == nil {
			return nil, errors.New("artemis: logs cannot be read")
		}
		seen, err := webRead(ctx, s, webVitalSeen(w, field), added)
		if err != nil || len(seen) == 0 {
			return []Sample{}, err
		}
		p75, err := webRead(ctx, s, webVitalQuery(w, field), func(a, b float64) float64 { return max(a, b) })
		if err != nil {
			return nil, err
		}
		return webSamples(m, seen, func(app string) (float64, bool) { v, ok := p75[app]; return v, ok }), nil
	}
}
