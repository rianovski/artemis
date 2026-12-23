package artemis

import (
	"context"
	"fmt"
	"net/url"
	"sort"
	"strings"
	"time"
)

// Exploitability for many vulnerabilities at once, for the Security page's
// ranking. KEV is the catalogue kevOf already keeps; EPSS is asked for in
// batches of epssBatch (FIRST takes a comma-separated list) and kept a day,
// a CVE FIRST does not score included, so the page does not ask again.

type epssEntry struct {
	score *EPSS
	at    time.Time
}

// epssBatch is how many CVEs one request to FIRST names.
const epssBatch = 100

// epssRetry spaces out requests after FIRST failed, so a page without the
// proxy does not wait on every load.
const epssRetry = 10 * time.Minute

// Exploits returns what KEV and EPSS say about ids (CVE ids, or ids that
// carry one), and per source ok, partial or unavailable. It never fails:
// the page ranks without a feed rather than not at all.
func (r *AdvisoryReader) Exploits(ctx context.Context, ids []string) (map[string]Exploitability, map[string]string) {
	out := map[string]Exploitability{}
	sources := map[string]string{"kev": "ok", "epss": "ok"}
	cves := []string{}
	seen := map[string]bool{}
	for _, id := range ids {
		if c := CVEOf(id); c != "" && !seen[c] {
			seen[c] = true
			cves = append(cves, c)
		}
	}
	sort.Strings(cves)
	if len(cves) == 0 {
		return out, sources
	}
	kevStatus := ""
	for _, c := range cves {
		k, status := r.kevOf(ctx, c)
		if status == "unavailable" {
			kevStatus = "unavailable"
			break
		}
		if k != nil {
			x := out[c]
			x.KEV = k
			out[c] = x
		}
	}
	if kevStatus != "" {
		sources["kev"] = kevStatus
	}
	scores, status := r.epssMany(ctx, cves)
	sources["epss"] = status
	for c, e := range scores {
		x := out[c]
		x.EPSS = e
		out[c] = x
	}
	return out, sources
}

func (r *AdvisoryReader) epssMany(ctx context.Context, cves []string) (map[string]*EPSS, string) {
	now := time.Now()
	out := map[string]*EPSS{}
	missing := []string{}
	r.epssMu.Lock()
	if r.epssCache == nil {
		r.epssCache = map[string]epssEntry{}
	}
	for _, c := range cves {
		if e, ok := r.epssCache[c]; ok && now.Sub(e.at) < r.maxAge {
			if e.score != nil {
				out[c] = e.score
			}
			continue
		}
		missing = append(missing, c)
	}
	waiting := !r.epssTried.IsZero() && now.Sub(r.epssTried) < epssRetry
	r.epssMu.Unlock()
	if len(missing) == 0 {
		return out, "ok"
	}
	if waiting {
		if len(out) > 0 {
			return out, "partial"
		}
		return out, "unavailable"
	}
	failed := 0
	for start := 0; start < len(missing); start += epssBatch {
		end := min(start+epssBatch, len(missing))
		batch := missing[start:end]
		got, err := r.epssFetch(ctx, batch)
		if err != nil {
			failed += len(batch)
			continue
		}
		r.epssMu.Lock()
		for _, c := range batch {
			r.epssCache[c] = epssEntry{score: got[c], at: now}
			if got[c] != nil {
				out[c] = got[c]
			}
		}
		r.epssMu.Unlock()
	}
	switch {
	case failed == 0:
		return out, "ok"
	case failed < len(missing):
		return out, "partial"
	default:
		// A caller that ran out of time says nothing about the feed.
		if ctx.Err() == nil {
			r.epssMu.Lock()
			r.epssTried = now
			r.epssMu.Unlock()
		}
		return out, "unavailable"
	}
}

func (r *AdvisoryReader) epssFetch(ctx context.Context, cves []string) (map[string]*EPSS, error) {
	var body struct {
		Data []struct {
			CVE        string `json:"cve"`
			EPSS       string `json:"epss"`
			Percentile string `json:"percentile"`
			Date       string `json:"date"`
		} `json:"data"`
	}
	q := url.Values{"cve": {strings.Join(cves, ",")}, "limit": {fmt.Sprint(len(cves))}}
	if _, err := r.get(ctx, r.epssURL+"?"+q.Encode(), 1<<20, &body); err != nil {
		return nil, err
	}
	out := map[string]*EPSS{}
	for _, d := range body.Data {
		var p, pc float64
		fmt.Sscanf(d.EPSS, "%g", &p)
		fmt.Sscanf(d.Percentile, "%g", &pc)
		out[d.CVE] = &EPSS{Probability: p, Percentile: pc, Date: d.Date}
	}
	return out, nil
}
