package artemis

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"net/url"
	"regexp"
	"strings"
	"sync"
	"time"
)

// Phase 13.5: what a vulnerability is, from public advisory data. Only the
// vulnerability's id is ever sent out (no image, workload or host): OSV for
// the description, affected packages, fixed versions, references and CVSS
// vector; FIRST EPSS for the probability of exploitation in the next 30 days;
// the CISA Known Exploited Vulnerabilities catalogue for exploitation in the
// wild. Answers are kept in observability.observability_cve_details and
// refreshed after a day; a source that cannot be reached leaves the rest
// usable and is named in Sources.

// Advisory is one vulnerability's public record.
type Advisory struct {
	ID         string            `json:"id"`
	Aliases    []string          `json:"aliases"`
	Summary    string            `json:"summary"`
	Details    string            `json:"details"`
	Published  string            `json:"published,omitempty"`
	Modified   string            `json:"modified,omitempty"`
	CVSSVector string            `json:"cvss_vector,omitempty"`
	CWEs       []string          `json:"cwes"`
	EPSS       *EPSS             `json:"epss,omitempty"`
	KEV        *KEV              `json:"kev,omitempty"`
	References []AdvisoryLink    `json:"references"`
	Affected   []AdvisoryPackage `json:"affected"`
	// Sources says what each lookup returned: ok, none (not known there) or unavailable.
	Sources   map[string]string `json:"sources"`
	FetchedAt time.Time         `json:"fetched_at"`
}

// EPSS is FIRST's exploit prediction for the next 30 days.
type EPSS struct {
	Probability float64 `json:"probability"`
	Percentile  float64 `json:"percentile"`
	Date        string  `json:"date"`
}

// KEV is a CISA Known Exploited Vulnerabilities entry.
type KEV struct {
	DateAdded      string `json:"date_added"`
	DueDate        string `json:"due_date"`
	Ransomware     string `json:"known_ransomware_use"`
	RequiredAction string `json:"required_action"`
	Name           string `json:"name"`
}

// AdvisoryLink is a reference; Type is OSV's (ADVISORY, FIX, PACKAGE, REPORT, WEB…).
type AdvisoryLink struct {
	Type string `json:"type"`
	URL  string `json:"url"`
}

// AdvisoryPackage is one affected package and the versions that fix it.
type AdvisoryPackage struct {
	Ecosystem string   `json:"ecosystem"`
	Name      string   `json:"name"`
	Fixed     []string `json:"fixed"`
}

// ErrInvalidAdvisoryID is an id that is not a CVE, GHSA or OSV-style id.
var ErrInvalidAdvisoryID = errors.New("artemis: invalid vulnerability id")

var advisoryID = regexp.MustCompile(`^(CVE-\d{4}-\d{4,7}|GHSA(-[23456789cfghjmpqrvwx]{4}){3}|[A-Z][A-Za-z0-9]{1,15}-[A-Za-z0-9:._-]{2,60})$`)

// ValidAdvisoryID reports whether id may be looked up.
func ValidAdvisoryID(id string) bool { return advisoryID.MatchString(id) }

// AdvisoryReader looks advisories up and caches them.
type AdvisoryReader struct {
	http    *http.Client
	db      *sql.DB
	store   *SQLAdapter
	osvURL  string
	epssURL string
	kevURL  string
	maxAge  time.Duration

	kevMu    sync.Mutex
	kev      map[string]KEV
	kevAt    time.Time
	kevTried time.Time
	kevDone  chan struct{} // closed when the download under way ends

	// epssMu guards the bulk scores the Security page ranks by (advisories_bulk.go).
	epssMu    sync.Mutex
	epssCache map[string]epssEntry
	epssTried time.Time
}

// NewAdvisoryReader reads through client (which carries the proxy) and caches in store.
func NewAdvisoryReader(client *http.Client, store *SQLAdapter) *AdvisoryReader {
	if client == nil {
		client = &http.Client{Timeout: 12 * time.Second}
	}
	r := &AdvisoryReader{http: client, store: store, osvURL: "https://api.osv.dev/v1/vulns/", epssURL: "https://api.first.org/data/v1/epss",
		kevURL: "https://www.cisa.gov/sites/default/files/feeds/known_exploited_vulnerabilities.json", maxAge: 24 * time.Hour}
	if store != nil {
		r.db = store.db
	}
	return r
}

// Advisory returns id's record, from the cache when it is under a day old
// and every feed answered for it.
func (r *AdvisoryReader) Advisory(ctx context.Context, id string) (*Advisory, error) {
	id = strings.TrimSpace(id)
	if !ValidAdvisoryID(id) {
		return nil, ErrInvalidAdvisoryID
	}
	cached, _ := r.cached(ctx, id)
	if cached != nil && time.Since(cached.FetchedAt) < r.maxAge && !cached.partial() {
		return cached, nil
	}
	fresh := r.fetch(ctx, id)
	if fresh.Sources["osv"] == "unavailable" && cached != nil {
		// Keep the older record rather than a thinner one; say it is old.
		cached.Sources["osv"] = "cached"
		return cached, nil
	}
	r.save(ctx, fresh)
	return fresh, nil
}

// partial says a feed did not answer when the record was made.
func (a *Advisory) partial() bool {
	for _, status := range a.Sources {
		if status == "unavailable" {
			return true
		}
	}
	return false
}

func (r *AdvisoryReader) fetch(ctx context.Context, id string) *Advisory {
	out := &Advisory{ID: id, Aliases: []string{}, CWEs: []string{}, References: []AdvisoryLink{}, Affected: []AdvisoryPackage{}, Sources: map[string]string{}, FetchedAt: time.Now().UTC()}
	var wg sync.WaitGroup
	var mu sync.Mutex
	cve := id
	wg.Add(1)
	go func() {
		defer wg.Done()
		status := r.osv(ctx, id, out, &mu)
		mu.Lock()
		out.Sources["osv"] = status
		mu.Unlock()
	}()
	wg.Wait()
	if !strings.HasPrefix(cve, "CVE-") {
		for _, alias := range out.Aliases {
			if strings.HasPrefix(alias, "CVE-") {
				cve = alias
				break
			}
		}
	}
	if !strings.HasPrefix(cve, "CVE-") {
		out.Sources["epss"], out.Sources["kev"] = "none", "none"
		return out
	}
	wg.Add(2)
	go func() {
		defer wg.Done()
		e, status := r.epss(ctx, cve)
		mu.Lock()
		out.EPSS, out.Sources["epss"] = e, status
		mu.Unlock()
	}()
	go func() {
		defer wg.Done()
		k, status := r.kevOf(ctx, cve)
		mu.Lock()
		out.KEV, out.Sources["kev"] = k, status
		mu.Unlock()
	}()
	wg.Wait()
	return out
}

func (r *AdvisoryReader) get(ctx context.Context, raw string, limit int64, into any) (int, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, raw, nil)
	if err != nil {
		return 0, err
	}
	req.Header.Set("Accept", "application/json")
	req.Header.Set("User-Agent", "artemis-insight")
	resp, err := r.http.Do(req)
	if err != nil {
		return 0, err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		_, _ = io.Copy(io.Discard, io.LimitReader(resp.Body, 1<<16))
		return resp.StatusCode, fmt.Errorf("status %d", resp.StatusCode)
	}
	return resp.StatusCode, json.NewDecoder(io.LimitReader(resp.Body, limit)).Decode(into)
}

func (r *AdvisoryReader) osv(ctx context.Context, id string, out *Advisory, mu *sync.Mutex) string {
	var body struct {
		ID        string   `json:"id"`
		Aliases   []string `json:"aliases"`
		Summary   string   `json:"summary"`
		Details   string   `json:"details"`
		Published string   `json:"published"`
		Modified  string   `json:"modified"`
		Severity  []struct {
			Type  string `json:"type"`
			Score string `json:"score"`
		} `json:"severity"`
		Affected []struct {
			Package struct {
				Ecosystem string `json:"ecosystem"`
				Name      string `json:"name"`
			} `json:"package"`
			Ranges []struct {
				Events []map[string]string `json:"events"`
			} `json:"ranges"`
			Severity []struct {
				Type  string `json:"type"`
				Score string `json:"score"`
			} `json:"severity"`
		} `json:"affected"`
		References []AdvisoryLink `json:"references"`
		Database   struct {
			CWEs []string `json:"cwe_ids"`
		} `json:"database_specific"`
	}
	code, err := r.get(ctx, r.osvURL+url.PathEscape(id), 4<<20, &body)
	if code == http.StatusNotFound {
		return "none"
	}
	if err != nil {
		return "unavailable"
	}
	mu.Lock()
	defer mu.Unlock()
	out.Aliases = append(out.Aliases, body.Aliases...)
	out.Summary, out.Details, out.Published, out.Modified = body.Summary, trimText(body.Details, 6000), body.Published, body.Modified
	out.CWEs = append(out.CWEs, body.Database.CWEs...)
	vector := func(list []struct {
		Type  string `json:"type"`
		Score string `json:"score"`
	}) string {
		best := ""
		for _, s := range list {
			if strings.HasPrefix(s.Score, "CVSS:3") && (best == "" || s.Score > best) {
				best = s.Score
			}
		}
		return best
	}
	out.CVSSVector = vector(body.Severity)
	seen := map[string]int{}
	for _, a := range body.Affected {
		if out.CVSSVector == "" {
			out.CVSSVector = vector(a.Severity)
		}
		key := a.Package.Ecosystem + "|" + a.Package.Name
		i, ok := seen[key]
		if !ok {
			if len(out.Affected) >= 40 {
				continue
			}
			out.Affected = append(out.Affected, AdvisoryPackage{Ecosystem: a.Package.Ecosystem, Name: a.Package.Name, Fixed: []string{}})
			i = len(out.Affected) - 1
			seen[key] = i
		}
		for _, rg := range a.Ranges {
			for _, ev := range rg.Events {
				if f := ev["fixed"]; f != "" && !containsString(out.Affected[i].Fixed, f) && len(out.Affected[i].Fixed) < 12 {
					out.Affected[i].Fixed = append(out.Affected[i].Fixed, f)
				}
			}
		}
	}
	for _, ref := range body.References {
		if len(out.References) >= 30 {
			break
		}
		if u, err := url.Parse(ref.URL); err == nil && (u.Scheme == "https" || u.Scheme == "http") {
			out.References = append(out.References, ref)
		}
	}
	return "ok"
}

func (r *AdvisoryReader) epss(ctx context.Context, cve string) (*EPSS, string) {
	var body struct {
		Data []struct {
			EPSS       string `json:"epss"`
			Percentile string `json:"percentile"`
			Date       string `json:"date"`
		} `json:"data"`
	}
	if _, err := r.get(ctx, r.epssURL+"?cve="+url.QueryEscape(cve), 1<<16, &body); err != nil {
		return nil, "unavailable"
	}
	if len(body.Data) == 0 {
		return nil, "none"
	}
	var p, pc float64
	fmt.Sscanf(body.Data[0].EPSS, "%g", &p)
	fmt.Sscanf(body.Data[0].Percentile, "%g", &pc)
	return &EPSS{Probability: p, Percentile: pc, Date: body.Data[0].Date}, "ok"
}

// kevRetry spaces the tries after a failed download; kevReadTimeout ends one.
const (
	kevRetry       = time.Minute
	kevReadTimeout = 30 * time.Second
)

// kevOf says whether the catalogue lists cve: ok, none, or unavailable when
// there is no catalogue to ask.
func (r *AdvisoryReader) kevOf(ctx context.Context, cve string) (*KEV, string) {
	list := r.kevCatalogue(ctx)
	if list == nil {
		return nil, "unavailable"
	}
	if k, ok := list[cve]; ok {
		return &k, "ok"
	}
	return nil, "none"
}

// kevCatalogue returns the catalogue (about 2 MB), downloaded at most once a
// day; a day-old one serves while the next is read. The download does not
// end with the caller that asked for it: a page waits a second and a half,
// and one that gave up must not leave the callers after it without the list.
// nil when there is none yet.
func (r *AdvisoryReader) kevCatalogue(ctx context.Context) map[string]KEV {
	r.kevMu.Lock()
	old := r.kev == nil || time.Since(r.kevAt) > r.maxAge
	if old && r.kevDone == nil && time.Since(r.kevTried) > kevRetry {
		r.kevTried, r.kevDone = time.Now(), make(chan struct{})
		go r.readKEV(context.WithoutCancel(ctx), r.kevDone)
	}
	list, done := r.kev, r.kevDone
	r.kevMu.Unlock()
	if list != nil || done == nil {
		return list
	}
	select {
	case <-done:
	case <-ctx.Done():
		return nil
	}
	r.kevMu.Lock()
	defer r.kevMu.Unlock()
	return r.kev
}

// readKEV downloads the catalogue, keeps it and closes done.
func (r *AdvisoryReader) readKEV(ctx context.Context, done chan struct{}) {
	ctx, cancel := context.WithTimeout(ctx, kevReadTimeout)
	defer cancel()
	var feed struct {
		Vulnerabilities []struct {
			CVE        string `json:"cveID"`
			Name       string `json:"vulnerabilityName"`
			DateAdded  string `json:"dateAdded"`
			DueDate    string `json:"dueDate"`
			Action     string `json:"requiredAction"`
			Ransomware string `json:"knownRansomwareCampaignUse"`
		} `json:"vulnerabilities"`
	}
	_, err := r.get(ctx, r.kevURL, 16<<20, &feed)
	if err == nil && len(feed.Vulnerabilities) == 0 {
		err = errors.New("the catalogue is empty")
	}
	if err != nil {
		slog.WarnContext(ctx, "observability: the CISA KEV catalogue could not be read", slog.String("cause", err.Error()))
	}
	list := make(map[string]KEV, len(feed.Vulnerabilities))
	for _, v := range feed.Vulnerabilities {
		list[v.CVE] = KEV{DateAdded: v.DateAdded, DueDate: v.DueDate, Ransomware: v.Ransomware, RequiredAction: trimText(v.Action, 600), Name: v.Name}
	}
	r.kevMu.Lock()
	defer r.kevMu.Unlock()
	if err == nil {
		r.kev, r.kevAt = list, time.Now()
	}
	r.kevDone = nil
	close(done)
}

func (r *AdvisoryReader) cached(ctx context.Context, id string) (*Advisory, error) {
	if r.db == nil {
		return nil, nil
	}
	r.store.ensureSchema(ctx)
	var raw []byte
	err := r.db.QueryRowContext(ctx, `SELECT data FROM observability.observability_cve_details WHERE id = $1`, id).Scan(&raw)
	if err != nil {
		return nil, err
	}
	var a Advisory
	if err := json.Unmarshal(raw, &a); err != nil {
		return nil, err
	}
	if a.Sources == nil {
		a.Sources = map[string]string{}
	}
	return &a, nil
}

func (r *AdvisoryReader) save(ctx context.Context, a *Advisory) {
	if r.db == nil || a.Sources["osv"] == "unavailable" {
		return
	}
	raw, err := json.Marshal(a)
	if err != nil {
		return
	}
	r.store.ensureSchema(ctx)
	_, _ = r.db.ExecContext(ctx, `INSERT INTO observability.observability_cve_details (id, data, fetched_at) VALUES ($1, $2, $3)
		ON CONFLICT (id) DO UPDATE SET data = EXCLUDED.data, fetched_at = EXCLUDED.fetched_at`, a.ID, raw, a.FetchedAt)
}

func trimText(s string, max int) string {
	if len(s) <= max {
		return s
	}
	return s[:max] + "…"
}

func containsString(list []string, v string) bool {
	for _, x := range list {
		if x == v {
			return true
		}
	}
	return false
}
