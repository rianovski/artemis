package artemis

import (
	"context"
	"fmt"
	"sort"
	"time"
)

// What the people using the web and mobile apps meet, for Home: an app can
// fail in the browser or on the phone while every server answers well.

// AppCheck is one app lately. A mobile app has Crashed
// and Frozen, a web app the others.
type AppCheck struct {
	App      string
	Mobile   bool
	Sessions float64
	// Sessions with a JavaScript error, and with a request answered 5xx.
	Errors, Failed float64
	// LCPMillis is the 75th percentile, over Loads page loads.
	LCPMillis *float64
	Loads     float64
	// Sessions that crashed, and that stopped responding (ANR).
	Crashed, Frozen float64
}

const (
	// Web apps are read over webMonitorWindow. A phone sends a crash at the next start of the app, so it comes late.
	appMobileWindow = time.Hour

	// A share is judged from this many sessions, and from this many hit: one
	// person with a broken browser extension is not a broken app.
	healthAppSessions, healthAppHit = webMonitorMin, 3.0

	// Script errors are often harmless, so they never make an issue critical.
	healthAppErrors                                = 10.0
	healthAppFailedWarn, healthAppFailedCritical   = 5.0, 20.0
	healthAppCrashedWarn, healthAppCrashedCritical = 1.0, 5.0
	healthAppFrozenWarn, healthAppFrozenCritical   = 0.5, 2.0
	// Google rates a largest paint above 4 s as poor.
	healthAppLCPPoor = 4000.0
)

// mobileSessions counts the sessions per mobile app that have a line the
// filter keeps.
func mobileSessions(w Workspace, filter string) string {
	return fmt.Sprintf(`count by (service_name) (sum by (service_name, session_id) (count_over_time(%s | kind!="replay"%s | logfmt session_id | session_id!="" [%s])))`,
		mobileSelector(w, ""), filter, promDuration(appMobileWindow))
}

// AppChecks reads every web and mobile app of the workspace, by name. A
// workspace without such an app costs two queries.
func (s *Service) AppChecks(ctx context.Context, w Workspace) ([]AppCheck, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	var web, errored, failed, loads, lcp, mobile, crashed, frozen map[string]float64
	read := func(into *map[string]float64, query string) func(context.Context) error {
		return func(ctx context.Context) error {
			got, err := webRead(ctx, s, query, added)
			*into = got
			return err
		}
	}
	if err := mobileJobs(ctx, []func(context.Context) error{read(&web, webSessions(w, webAnySession)), read(&mobile, mobileSessions(w, ""))}); err != nil {
		return nil, err
	}
	more := []func(context.Context) error{}
	if len(web) > 0 {
		more = append(more, read(&errored, webSessions(w, webErrorSession)), read(&failed, webSessions(w, webFailingSession)),
			read(&loads, webVitalSeen(w, "lcp")), func(ctx context.Context) error {
				got, err := webRead(ctx, s, webVitalQuery(w, "lcp"), func(a, b float64) float64 { return max(a, b) })
				lcp = got
				return err
			})
	}
	if len(mobile) > 0 {
		more = append(more, read(&crashed, mobileSessions(w, ` | kind="crash"`)), read(&frozen, mobileSessions(w, ` | kind="anr"`)))
	}
	if err := mobileJobs(ctx, more); err != nil {
		return nil, err
	}
	out := []AppCheck{}
	for app, n := range web {
		c := AppCheck{App: app, Sessions: n, Errors: errored[app], Failed: failed[app], Loads: loads[app]}
		if v, ok := lcp[app]; ok {
			c.LCPMillis = &v
		}
		out = append(out, c)
	}
	for app, n := range mobile {
		out = append(out, AppCheck{App: app, Mobile: true, Sessions: n, Crashed: crashed[app], Frozen: frozen[app]})
	}
	sort.Slice(out, func(i, j int) bool {
		if out[i].App != out[j].App {
			return out[i].App < out[j].App
		}
		return !out[i].Mobile && out[j].Mobile
	})
	return out, nil
}

func (b *healthBuilder) apps() (checked, found int) {
	for _, c := range b.in.Apps {
		checked++
		view, window := "rum", "15 minutes"
		if c.Mobile {
			view, window = "mobile", "hour"
		}
		add := func(severity, title, detail, reason string, value float64) {
			found++
			b.add(HealthEntity{Kind: "service", Name: c.App}, HealthSignal{Source: "app", Severity: severity, Title: title, Detail: detail, Reason: reason, Value: &value, View: view})
		}
		// critical is over 100 where the share alone never is.
		share := func(hit, warn, critical float64, title, reason string) {
			if c.Sessions < healthAppSessions || hit < healthAppHit {
				return
			}
			pct := min(100, 100*hit/c.Sessions)
			if pct < warn {
				return
			}
			severity := HealthWarning
			if pct >= critical {
				severity = HealthCritical
			}
			add(severity, fmt.Sprintf(title, pctText(pct)), fmt.Sprintf("%.0f of %.0f sessions in the last %s", hit, c.Sessions, window), reason, pct)
		}
		if c.Mobile {
			share(c.Crashed, healthAppCrashedWarn, healthAppCrashedCritical, "The app crashes in %s of sessions", "mobile_crash_free")
			share(c.Frozen, healthAppFrozenWarn, healthAppFrozenCritical, "The app stops responding in %s of sessions", "mobile_anr")
			continue
		}
		share(c.Failed, healthAppFailedWarn, healthAppFailedCritical, "%s of visitors get a failed request", "web_failed_sessions")
		share(c.Errors, healthAppErrors, 101, "%s of visitors hit a JavaScript error", "web_error_sessions")
		if c.LCPMillis != nil && *c.LCPMillis >= healthAppLCPPoor && c.Loads >= healthAppSessions {
			add(HealthWarning, fmt.Sprintf("Pages take %s s to appear", trimFloat(*c.LCPMillis/1000)),
				fmt.Sprintf("a quarter of %.0f page loads in the last %s was slower still (LCP p75; good is up to 2.5 s)", c.Loads, window), "web_lcp", *c.LCPMillis)
		}
	}
	return checked, found
}
