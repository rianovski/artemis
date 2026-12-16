package artemis

import (
	"context"
	"regexp"
	"sort"
	"strings"
	"time"
)

// Phase M0 of docs/OBSERVABILITY_MOBILE_RUM_PLAN.md: one filter for every
// Mobile route, in the explorers' search syntax
// (`version:2.4.1 -os:iOS user:budi* country:ID region:north "timeout"`).
// The page sends the text; it is parsed and checked here and turned into a
// LogQL pipeline by fixed rules, after the workspace's own selector. The page
// never sends LogQL.

// mobileSearchKeys are the keys with a fixed line field. Any other key is one
// of the app's own attributes (setAttribute), stored as custom_<key>.
var mobileSearchKeys = map[string]string{
	"env": "app_env", "version": "app_version", "build": "app_build",
	"os": "os_name", "os.version": "os_version", "sdk.version": "sdk_version",
	"country": "geo_country", "region": "geo_region", "city": "geo_city",
	"device": "device_model", "model": "device_model", "device.type": "device_type", "manufacturer": "device_manufacturer",
	"network": "network_type", "carrier": "network_carrier", "install_source": "install_source",
	"screen": "screen", "locale": "locale", "timezone": "timezone",
	"user.id": "user_id", "user.name": "user_name", "user.email": "user_email", "user.role": "user_role", "role": "user_role",
	"session": "session_id", "outcome": "outcome", "event": "event",
}

// mobileUserFields are what `user:` matches: who the user is, by any of them.
var mobileUserFields = []string{"user_id", "user_name", "user_email"}

// MobileKinds are the event kinds a line can be (`kind:` filters them).
// Replay segments are never counted or listed with the rest.
var MobileKinds = map[string]bool{
	"session": true, "app_start": true, "screen": true, "action": true, "request": true, "crash": true,
	"error": true, "anr": true, "freeze": true, "vitals": true, "network": true, "custom": true, "journey": true,
}

var (
	mobileCustomKey   = regexp.MustCompile(`[^A-Za-z0-9_]`)
	mobileCustomValid = regexp.MustCompile(`^[A-Za-z0-9_]{1,48}$`)
)

const maxMobileSearchValue = 128

// MobileSearch is a parsed Mobile filter. The zero value matches everything
// but replay segments.
type MobileSearch struct {
	kinds, notKinds []string
	text            []string
	// conds are rendered LogQL label filters, each over fields named in fields.
	conds  []string
	fields []string
	// runConds filter on what a run sets (user, the app's attributes and
	// flags), which SDKs before 0.3.0 leave off a crash sent the next launch.
	// sessions are the sessions they matched (MobileSessionScope): any line of
	// those sessions counts, so the crash keeps its session's context.
	runConds    []string
	runFields   []string
	sessions    []string
	sessionsCut bool
}

// runField is a field a run sets for itself rather than one every line of
// the device carries.
func runField(field string) bool {
	return strings.HasPrefix(field, "user_") || strings.HasPrefix(field, "custom_") || strings.HasPrefix(field, "flag_")
}

// ParseMobileSearch checks a search and renders it. Terms with the same key
// are alternatives (`version:1 version:2` is either); different keys must all
// hold; a leading "-" excludes; a value ending in "*" matches by prefix.
func ParseMobileSearch(input string) (MobileSearch, error) {
	out := MobileSearch{}
	parsed, err := ParseSearch(input)
	if err != nil {
		return out, err
	}
	keys, groups := parsed.grouped()
	fields := map[string]bool{}
	for _, k := range keys {
		terms := groups[k]
		key := strings.ToLower(terms[0].Key)
		negate := terms[0].Negate
		if key == "kind" {
			for _, t := range terms {
				v := strings.ToLower(t.Value)
				if !MobileKinds[v] {
					return MobileSearch{}, ErrInvalidSearch
				}
				if negate {
					out.notKinds = append(out.notKinds, v)
				} else {
					out.kinds = append(out.kinds, v)
				}
			}
			continue
		}
		targets, ok := mobileFieldsOf(key)
		if !ok {
			return MobileSearch{}, ErrInvalidSearch
		}
		alternatives := []string{}
		for _, t := range terms {
			if len(t.Value) > maxMobileSearchValue {
				return MobileSearch{}, ErrInvalidSearch
			}
			for _, field := range targets {
				m, ok := mobileMatcher(field, t.Value, negate)
				if !ok {
					return MobileSearch{}, ErrInvalidSearch
				}
				alternatives = append(alternatives, m)
			}
			for _, field := range targets {
				fields[field] = true
			}
		}
		// Excluding: none of them may match; including: any one may.
		joiner := " or "
		if negate {
			joiner = " and "
		}
		cond := strings.Join(alternatives, joiner)
		if len(alternatives) > 1 {
			cond = "(" + cond + ")"
		}
		run := !negate
		for _, field := range targets {
			run = run && runField(field)
		}
		if run {
			out.runConds = append(out.runConds, cond)
			out.runFields = append(out.runFields, targets...)
			continue
		}
		out.conds = append(out.conds, cond)
	}
	for _, text := range parsed.Text {
		if len(text) > maxMobileSearchValue {
			return MobileSearch{}, ErrInvalidSearch
		}
		out.text = append(out.text, text)
	}
	for field := range fields {
		out.fields = append(out.fields, field)
	}
	sort.Strings(out.fields)
	return out, nil
}

// mobileFieldsOf is the line field(s) a search key filters.
func mobileFieldsOf(key string) ([]string, bool) {
	if key == "user" {
		return mobileUserFields, true
	}
	if field, ok := mobileSearchKeys[key]; ok {
		return []string{field}, true
	}
	// A feature flag: `flag.new_checkout` reads flag_new_checkout.
	if name, ok := strings.CutPrefix(key, "flag."); ok {
		if !mobileCustomValid.MatchString(name) {
			return nil, false
		}
		return []string{"flag_" + name}, true
	}
	// The app's own attribute: `custom.team.code`, `@region` (when region is not
	// a fixed key) and `team_code` all read custom_<key>, as the SDKs name it.
	name := mobileCustomKey.ReplaceAllString(strings.TrimPrefix(key, "custom."), "_")
	name = strings.Trim(name, "_")
	if !mobileCustomValid.MatchString(name) {
		return nil, false
	}
	return []string{"custom_" + name}, true
}

// mobileMatcher is one field's label filter; "abc*" matches by prefix.
func mobileMatcher(field, value string, negate bool) (string, bool) {
	if strings.ContainsAny(value, "\x00\n\r") {
		return "", false
	}
	if prefix, ok := strings.CutSuffix(value, "*"); ok {
		if prefix == "" || strings.Contains(prefix, "*") {
			return "", false
		}
		op := "=~"
		if negate {
			op = "!~"
		}
		return field + op + quote(regexp.QuoteMeta(prefix)+".*"), true
	}
	if strings.Contains(value, "*") {
		return "", false
	}
	op := "="
	if negate {
		op = "!="
	}
	return field + op + quote(value), true
}

// Empty says the search filters nothing.
func (q MobileSearch) Empty() bool {
	return len(q.kinds)+len(q.notKinds)+len(q.text)+len(q.conds) == 0
}

// withSession adds a session id to the search (the session panel's own filter).
func (q MobileSearch) withSession(session string) MobileSearch {
	if session == "" {
		return q
	}
	q.conds = append(append([]string{}, q.conds...), "session_id="+quote(session))
	q.fields = append(append([]string{}, q.fields...), "session_id")
	return q
}

// pipeline is the LogQL after the selector. extra names further fields the
// caller filters or unwraps; they are extracted in the same parser stage.
// Kinds come first (stream metadata, no parsing), then text, then one
// logfmt stage with only the fields needed, then the field filters.
func (q MobileSearch) pipeline(extra ...string) string {
	var b strings.Builder
	b.WriteString(` | kind!="replay"`)
	if len(q.kinds) > 0 {
		b.WriteString(` | kind=~` + quote("^(?:"+strings.Join(q.kinds, "|")+")$"))
	}
	if len(q.notKinds) > 0 {
		b.WriteString(` | kind!~` + quote("^(?:"+strings.Join(q.notKinds, "|")+")$"))
	}
	for _, text := range q.text {
		b.WriteString(` |~ ` + quote("(?i)"+regexp.QuoteMeta(text)))
	}
	fields := map[string]bool{}
	for _, f := range append(append([]string{}, q.fields...), extra...) {
		fields[f] = true
	}
	if len(q.sessions) > 0 {
		fields["session_id"] = true
	}
	// A flag an SDK before 0.3.0 sent as an attribute (setAttribute("flag_x"))
	// arrives as custom_flag_x: read it as flag_x when that is empty.
	var flags []string
	for f := range fields {
		if strings.HasPrefix(f, "flag_") {
			flags = append(flags, f)
		}
	}
	sort.Strings(flags)
	for _, f := range flags {
		fields["custom_"+f] = true
	}
	if len(fields) > 0 {
		names := make([]string, 0, len(fields))
		for f := range fields {
			names = append(names, f)
		}
		sort.Strings(names)
		b.WriteString(` | logfmt ` + strings.Join(names, ", "))
	}
	for _, f := range flags {
		b.WriteString(` | label_format ` + f + `="{{ or .` + f + ` .custom_` + f + ` }}"`)
	}
	for _, cond := range q.conds {
		b.WriteString(` | ` + cond)
	}
	if len(q.sessions) == 0 {
		for _, cond := range q.runConds {
			b.WriteString(` | ` + cond)
		}
	} else {
		b.WriteString(` | ((` + strings.Join(q.runConds, " and ") + `) or session_id=~` + quote("^(?:"+strings.Join(q.sessions, "|")+")$") + `)`)
	}
	return b.String()
}

// mobileSessionMax is how many sessions a run filter joins by id; past it the
// filter reads the lines' own fields only, as before.
const mobileSessionMax = 400

// MobileSessionScope finds the sessions a search's run filters match between
// from and to, so the lines of those sessions that do not carry the run's
// context (a crash sent on the next launch by an SDK before 0.3.0) still
// count. Without run filters, on a failed read or past mobileSessionMax the
// search is returned as it was.
func (s *Service) MobileSessionScope(ctx context.Context, w Workspace, app string, q MobileSearch, from, to time.Time) MobileSearch {
	if len(q.runConds) == 0 || s.lt == nil || !to.After(from) {
		return q
	}
	fields := append([]string{"session_id"}, q.runFields...)
	sort.Strings(fields)
	query := `sum by (session_id) (count_over_time(` + mobileSelector(w, app) + ` | kind!="replay" | logfmt ` +
		strings.Join(uniqueStrings(fields), ", ") + ` | session_id!="" | ` + strings.Join(q.runConds, " and ") +
		` [` + logqlDuration(to.Sub(from)) + `]))`
	samples, err := s.lt.LokiVector(ctx, query, to)
	if err != nil {
		return q
	}
	ids := make([]string, 0, len(samples))
	for _, sample := range samples {
		if id := sample.Labels["session_id"]; mobileSessionID.MatchString(id) {
			ids = append(ids, id)
		}
	}
	if len(ids) == 0 {
		return q
	}
	if len(ids) > mobileSessionMax {
		q.sessionsCut = true
		return q
	}
	sort.Strings(ids)
	q.sessions = ids
	return q
}

func uniqueStrings(in []string) []string {
	seen := map[string]bool{}
	out := in[:0:0]
	for _, v := range in {
		if !seen[v] {
			seen[v] = true
			out = append(out, v)
		}
	}
	return out
}

// mobileSelector is a workspace's mobile streams, one app's when app is set.
func mobileSelector(w Workspace, app string) string {
	sel := `{cluster=` + quote(w.Cluster) + `,project=` + quote(w.Project) + `,source="mobile"`
	if app != "" {
		sel += `,service_name=` + quote(app)
	}
	return sel + `}`
}

// mobileScopeFrom is where a run filter looks for its sessions: span before
// end, never past what the log store keeps.
func (s *Service) mobileScopeFrom(end time.Time, span time.Duration) time.Time {
	from := end.Add(-span)
	if kept := s.now().Add(-mobileLogRetention); from.Before(kept) {
		return kept
	}
	return from
}
