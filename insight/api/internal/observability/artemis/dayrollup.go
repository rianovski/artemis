package artemis

import (
	"fmt"
	"time"
)

// The hub's hourly points of what pages of days read (ruler group
// artemis-days-1h, 2026-12-23): security events, Kubernetes' events, pod
// owners and tags, running images, containers' CPU, memory, memory kills and
// restarts. Read raw, a week of each is every sample of the week, 8-22 s
// (2026-12-23). They are read from EnableServiceRollups' time on. A
// point at hour H covers (H-62m, H-2m], so a window's points tile, and the
// last hour or so is not in yet: what shows the present adds the last dayTail
// from the raw series (overDays).
//
// A page picks them itself (batch.days): a query someone wrote never changes
// under them.
const (
	dayTetragon   = "artemis:tetragon_events:increase1h"
	dayEventSeen  = "artemis:k8s_event_last_seen_seconds:max1h"
	dayEventCount = "artemis:k8s_event_count:max1h"
	dayPodOwner   = "artemis:pod_owner:last1h"
	dayPodTags    = "artemis:pod_tags:last1h"
	dayImageFirst = "artemis:container_image:first1h"
	dayImageLast  = "artemis:container_image:last1h"
	dayCPU        = "artemis:container_cpu:cores1h"
	dayCPUPeak    = "artemis:container_cpu:peak1h"
	dayMemory     = "artemis:container_memory:avg1h"
	dayMemoryPeak = "artemis:container_memory:max1h"
	dayOOM        = "artemis:container_oom_events:increase1h"
	dayRestarts   = "artemis:container_restarts:increase1h"
)

// dayTail is how much of the present is read raw beside the hourly points: the
// hour not over yet, the two minutes a point lags, and a point still missing
// just after the hour.
const dayTail = 2 * time.Hour

// hasDays is whether r is read from the hourly points: whole hours, at least
// hourlyFrom of them, that the points hold from before the range's start on.
func hasDays(r Range, before time.Duration) bool {
	end := r.End
	if end.IsZero() {
		end = time.Now()
	}
	return r.Duration >= hourlyFrom && r.Duration%time.Hour == 0 && heldFrom(end.Add(-r.Duration-before))
}

// days is hasDays for the batch's range.
func (b *batch) days() bool { return hasDays(b.r, 0) }

// daysBy is days for a chart whose points each cover window.
func (b *batch) daysBy(window time.Duration) bool { return b.days() && window%time.Hour == 0 }

// overDays is fn over window of series that keep their labels: the hourly
// points, and the last dayTail of the raw series. The caller's max or min by
// joins the two.
func overDays(fn, hourly, rawFn, raw string, window time.Duration) string {
	return fmt.Sprintf(`(label_replace(%s(%s[%s]), "part", "hours", "", "") or %s(%s[%s]))`,
		fn, hourly, promDuration(window), rawFn, raw, promDuration(dayTail))
}

// hourPassed is how long ago the newest hourly point ended: what has happened
// since is in no point yet.
func hourPassed(at time.Time) time.Duration {
	return at.Sub(at.Truncate(time.Hour)) + 2*time.Minute
}
