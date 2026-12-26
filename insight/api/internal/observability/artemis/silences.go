package artemis

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"regexp"
	"slices"
	"strings"
	"time"
	_ "time/tzdata" // an image without zone files still knows them
	"unicode"
)

// Silences (2026-12-26): times when a workspace's monitors change without
// telling anyone, once (a maintenance window) or every week (quiet hours). The
// monitor is still evaluated and its history still written; only its messages
// are recorded as "silenced" (notify.go). What is still wrong when a silence
// ends is announced then, so a window never hides a problem for good.

// Silence covers what matches all of the conditions it has; without any it
// covers the whole workspace.
type Silence struct {
	ID   int64  `json:"id"`
	Name string `json:"name"`

	MonitorID int64 `json:"monitor_id"`
	// Service, Host and the labels' values may hold * for any text.
	Service string            `json:"service"`
	Host    string            `json:"host"`
	Labels  map[string]string `json:"labels"`

	// StartsAt and EndsAt are the window of a silence that happens once, and
	// optional limits of one that repeats.
	StartsAt *time.Time `json:"starts_at"`
	EndsAt   *time.Time `json:"ends_at"`

	// Repeats: on each of Days (0 is Sunday), from From to To ("22:00") in
	// Timezone. A To at or before From is on the next day.
	Repeats  bool   `json:"repeats"`
	Timezone string `json:"timezone"`
	Days     []int  `json:"days"`
	From     string `json:"from"`
	To       string `json:"to"`

	CreatedBy string    `json:"created_by"`
	UpdatedBy string    `json:"updated_by"`
	UpdatedAt time.Time `json:"updated_at"`

	// Worked out when listed.
	Active bool       `json:"active"`
	Until  *time.Time `json:"until,omitempty"`
	Next   *time.Time `json:"next,omitempty"`
}

var (
	// ErrInvalidSilence carries the reason in its message.
	ErrInvalidSilence = errors.New("artemis: invalid silence")
	// ErrSilenceNotFound is a silence that does not exist in the workspace.
	ErrSilenceNotFound = errors.New("artemis: silence not found")
)

const (
	maxSilences       = 200
	maxSilenceLabels  = 5
	maxSilenceOnce    = 31 * 24 * time.Hour
	silenceKeptFor    = 90 * 24 * time.Hour
	silenceValueLimit = 253
)

func invalidSilence(reason string) error { return fmt.Errorf("%w: %s", ErrInvalidSilence, reason) }

// SilenceReason is the reason inside an ErrInvalidSilence.
func SilenceReason(err error) string {
	return strings.TrimPrefix(err.Error(), ErrInvalidSilence.Error()+": ")
}

var silenceClock = regexp.MustCompile(`^([01][0-9]|2[0-3]):([0-5][0-9])$`)

func clockParts(text string) (hour, minute int) {
	_, _ = fmt.Sscanf(text, "%d:%d", &hour, &minute)
	return hour, minute
}

// SilenceLabels are the labels monitors group by, which a silence may name
// besides service and host.
func SilenceLabels() []string {
	out := []string{}
	for _, t := range MonitorTemplates {
		for _, label := range t.groupLabels {
			if label != "service_name" && label != "client" && label != "node" && label != "cluster" && !contains(out, label) {
				out = append(out, label)
			}
		}
	}
	slices.Sort(out)
	return out
}

// Valid returns the silence trimmed, or why it cannot be saved.
func (s Silence) Valid(now time.Time) (Silence, error) {
	badText := func(text string, limit int) bool {
		return len(text) > limit || strings.ContainsFunc(text, unicode.IsControl)
	}
	s.Name, s.Service, s.Host = strings.TrimSpace(s.Name), strings.TrimSpace(s.Service), strings.TrimSpace(s.Host)
	if s.Name == "" || badText(s.Name, 120) {
		return s, invalidSilence("say what the silence is for, in at most 120 characters")
	}
	if s.MonitorID < 0 || badText(s.Service, silenceValueLimit) || badText(s.Host, silenceValueLimit) {
		return s, invalidSilence("the service or host is not a name")
	}
	labels := map[string]string{}
	for key, value := range s.Labels {
		value = strings.TrimSpace(value)
		if !contains(SilenceLabels(), key) || value == "" || badText(value, silenceValueLimit) {
			return s, invalidSilence("choose a label from the list and give it a value")
		}
		labels[key] = value
	}
	if len(labels) > maxSilenceLabels {
		return s, invalidSilence(fmt.Sprintf("use at most %d labels", maxSilenceLabels))
	}
	s.Labels = labels
	if s.StartsAt != nil && s.EndsAt != nil && !s.EndsAt.After(*s.StartsAt) {
		return s, invalidSilence("the end must be after the start")
	}
	if s.EndsAt != nil && !s.EndsAt.After(now) {
		return s, invalidSilence("the end is already past")
	}
	if !s.Repeats {
		if s.StartsAt == nil || s.EndsAt == nil {
			return s, invalidSilence("give a start and an end")
		}
		if s.EndsAt.Sub(*s.StartsAt) > maxSilenceOnce {
			return s, invalidSilence("a silence lasts at most 31 days")
		}
		s.Timezone, s.Days, s.From, s.To = "", []int{}, "", ""
		return s, nil
	}
	if s.Timezone == "" || s.Timezone == "Local" {
		return s, invalidSilence("choose a time zone")
	}
	if _, err := time.LoadLocation(s.Timezone); err != nil || len(s.Timezone) > 64 {
		return s, invalidSilence("this time zone is not known: " + clipText(s.Timezone, 64))
	}
	if !silenceClock.MatchString(s.From) || !silenceClock.MatchString(s.To) {
		return s, invalidSilence("give the hours as 22:00")
	}
	days := []int{}
	for _, day := range s.Days {
		if day < 0 || day > 6 {
			return s, invalidSilence("choose the days")
		}
		if !slices.Contains(days, day) {
			days = append(days, day)
		}
	}
	if len(days) == 0 {
		return s, invalidSilence("choose at least one day")
	}
	slices.Sort(days)
	s.Days = days
	return s, nil
}

// window is the repetition that starts on now's date plus offset days, in the
// silence's own time zone; ok is false when that weekday is not one of Days.
// Wall-clock times are used, so 22:00 stays 22:00 when the clocks change.
func (s Silence) window(now time.Time, zone *time.Location, offset int) (start, end time.Time, ok bool) {
	local := now.In(zone)
	fromHour, fromMinute := clockParts(s.From)
	toHour, toMinute := clockParts(s.To)
	day := time.Date(local.Year(), local.Month(), local.Day()+offset, 12, 0, 0, 0, zone)
	if !slices.Contains(s.Days, int(day.Weekday())) {
		return start, end, false
	}
	nextDay := 0
	if s.To <= s.From {
		nextDay = 1
	}
	start = time.Date(day.Year(), day.Month(), day.Day(), fromHour, fromMinute, 0, 0, zone)
	end = time.Date(day.Year(), day.Month(), day.Day()+nextDay, toHour, toMinute, 0, 0, zone)
	if s.StartsAt != nil && start.Before(*s.StartsAt) {
		start = *s.StartsAt
	}
	if s.EndsAt != nil && end.After(*s.EndsAt) {
		end = *s.EndsAt
	}
	return start, end, end.After(start)
}

// At says whether the silence covers now and until when, or else when it next
// starts (nil: never again).
func (s Silence) At(now time.Time) (active bool, until, next *time.Time) {
	if !s.Repeats {
		switch {
		case s.StartsAt == nil || s.EndsAt == nil || !now.Before(*s.EndsAt):
			return false, nil, nil
		case now.Before(*s.StartsAt):
			return false, nil, s.StartsAt
		}
		return true, s.EndsAt, nil
	}
	zone, err := time.LoadLocation(s.Timezone)
	if err != nil {
		return false, nil, nil
	}
	from := now
	if s.StartsAt != nil && s.StartsAt.After(now) {
		from = *s.StartsAt
	}
	for offset := -1; offset <= 8; offset++ {
		start, end, ok := s.window(from, zone, offset)
		if !ok || !end.After(now) {
			continue
		}
		if start.After(now) {
			return false, nil, &start
		}
		return true, &end, nil
	}
	return false, nil, nil
}

// matchesText compares with * standing for any text.
func matchesText(pattern, value string) bool {
	parts := strings.Split(pattern, "*")
	if len(parts) == 1 {
		return pattern == value
	}
	if !strings.HasPrefix(value, parts[0]) {
		return false
	}
	value = value[len(parts[0]):]
	last := parts[len(parts)-1]
	for _, part := range parts[1 : len(parts)-1] {
		at := strings.Index(value, part)
		if at < 0 {
			return false
		}
		value = value[at+len(part):]
	}
	return strings.HasSuffix(value, last)
}

// covers reports whether the silence is about this group of this monitor.
// Something the monitor does not say (a host, for a service's errors) never
// matches: an unclear alert is sent.
func (s Silence) covers(m Monitor, labels map[string]string) bool {
	if s.MonitorID != 0 && s.MonitorID != m.ID {
		return false
	}
	if s.Service != "" {
		service := labels["service_name"]
		if service == "" {
			service = labels["client"]
		}
		if service == "" {
			service = m.Service
		}
		if service == "" || !matchesText(s.Service, service) {
			return false
		}
	}
	if s.Host != "" && (labels["node"] == "" || !matchesText(s.Host, labels["node"])) {
		return false
	}
	for key, pattern := range s.Labels {
		if labels[key] == "" || !matchesText(pattern, labels[key]) {
			return false
		}
	}
	return true
}

// silencedBy is the active silence that covers a group, nil for none.
func silencedBy(silences []Silence, m Monitor, labels map[string]string, now time.Time) *Silence {
	for i, s := range silences {
		if !s.covers(m, labels) {
			continue
		}
		if active, _, _ := s.At(now); active {
			return &silences[i]
		}
	}
	return nil
}

// ShowSilences works out where each silence stands and names, on each group of
// each monitor, the one that covers it now. Active ones come first, then the
// next to start, then the ended.
func ShowSilences(silences []Silence, monitors []Monitor, now time.Time) {
	for i := range silences {
		silences[i].Active, silences[i].Until, silences[i].Next = silences[i].At(now)
	}
	rank := func(s Silence) int {
		if s.Active {
			return 0
		}
		if s.Next != nil {
			return 1
		}
		return 2
	}
	slices.SortStableFunc(silences, func(a, b Silence) int {
		if rank(a) != rank(b) {
			return rank(a) - rank(b)
		}
		if a.Next != nil && b.Next != nil {
			return a.Next.Compare(*b.Next)
		}
		return strings.Compare(a.Name, b.Name)
	})
	for i := range monitors {
		for g := range monitors[i].Groups {
			if s := silencedBy(silences, monitors[i], monitors[i].Groups[g].Labels, now); s != nil {
				monitors[i].Groups[g].SilencedBy = s.Name
			}
		}
	}
}

// --- Store ---

// silenceSchema extends the monitor and outbox tables, so it runs after them.
var silenceSchema = []string{
	`CREATE TABLE IF NOT EXISTS observability.observability_monitor_silences (
		id BIGSERIAL PRIMARY KEY,
		cluster VARCHAR(253) NOT NULL,
		project VARCHAR(253) NOT NULL,
		name VARCHAR(120) NOT NULL,
		monitor_id BIGINT NOT NULL DEFAULT 0,
		service VARCHAR(253) NOT NULL DEFAULT '',
		host VARCHAR(253) NOT NULL DEFAULT '',
		labels JSONB NOT NULL DEFAULT '{}'::jsonb,
		starts_at TIMESTAMP WITH TIME ZONE,
		ends_at TIMESTAMP WITH TIME ZONE,
		repeats BOOLEAN NOT NULL DEFAULT FALSE,
		timezone VARCHAR(64) NOT NULL DEFAULT '',
		days JSONB NOT NULL DEFAULT '[]'::jsonb,
		from_time VARCHAR(5) NOT NULL DEFAULT '',
		to_time VARCHAR(5) NOT NULL DEFAULT '',
		created_by VARCHAR(255) NOT NULL DEFAULT '',
		updated_by VARCHAR(255) NOT NULL DEFAULT '',
		updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
	);`,
	`CREATE INDEX IF NOT EXISTS observability_monitor_silences_workspace_idx
		ON observability.observability_monitor_silences (cluster, project);`,
	`ALTER TABLE observability.observability_monitor_states ADD COLUMN IF NOT EXISTS labels JSONB NOT NULL DEFAULT '{}'::jsonb;`,
	`CREATE INDEX IF NOT EXISTS observability_notify_outbox_group_idx
		ON observability.observability_notify_outbox (monitor_id, group_key, id DESC);`,
}

const silenceColumns = `id, name, monitor_id, service, host, labels::text, starts_at, ends_at, repeats, timezone, days::text, from_time, to_time, created_by, updated_by, updated_at`

func decodeLabels(encoded string) map[string]string {
	labels := map[string]string{}
	if err := json.Unmarshal([]byte(encoded), &labels); err != nil || labels == nil {
		return map[string]string{}
	}
	return labels
}

func encodeLabels(labels map[string]string) string {
	if labels == nil {
		return "{}"
	}
	encoded, _ := json.Marshal(labels)
	return string(encoded)
}

func scanSilence(row monitorScanner) (Silence, error) {
	var (
		s            Silence
		labels, days string
		starts, ends sql.NullTime
	)
	if err := row.Scan(&s.ID, &s.Name, &s.MonitorID, &s.Service, &s.Host, &labels, &starts, &ends, &s.Repeats, &s.Timezone, &days,
		&s.From, &s.To, &s.CreatedBy, &s.UpdatedBy, &s.UpdatedAt); err != nil {
		return s, err
	}
	s.Labels, s.Days = decodeLabels(labels), []int{}
	_ = json.Unmarshal([]byte(days), &s.Days)
	if starts.Valid {
		s.StartsAt = &starts.Time
	}
	if ends.Valid {
		s.EndsAt = &ends.Time
	}
	return s, nil
}

// Silences lists a workspace's silences.
func (a *SQLAdapter) Silences(ctx context.Context, w Workspace) ([]Silence, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT `+silenceColumns+` FROM observability.observability_monitor_silences
		WHERE cluster = $1 AND project = $2 ORDER BY id`, w.Cluster, w.Project)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []Silence{}
	for rows.Next() {
		s, err := scanSilence(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, s)
	}
	return out, rows.Err()
}

// SaveSilence makes (ID 0) or replaces a silence, audited.
func (a *SQLAdapter) SaveSilence(ctx context.Context, w Workspace, s Silence, by string) (Silence, error) {
	s, err := s.Valid(time.Now())
	if err != nil {
		return Silence{}, err
	}
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return Silence{}, err
	}
	defer tx.Rollback()
	if s.MonitorID != 0 {
		var known bool
		if err := tx.QueryRowContext(ctx, `SELECT EXISTS (SELECT 1 FROM observability.observability_monitors WHERE id = $1 AND cluster = $2 AND project = $3)`,
			s.MonitorID, w.Cluster, w.Project).Scan(&known); err != nil {
			return Silence{}, err
		}
		if !known {
			return Silence{}, invalidSilence("this monitor no longer exists")
		}
	}
	days, _ := json.Marshal(s.Days)
	args := []any{w.Cluster, w.Project, s.Name, s.MonitorID, s.Service, s.Host, encodeLabels(s.Labels), s.StartsAt, s.EndsAt, s.Repeats, s.Timezone, string(days), s.From, s.To, clip(by, 255)}
	query := `INSERT INTO observability.observability_monitor_silences
		(cluster, project, name, monitor_id, service, host, labels, starts_at, ends_at, repeats, timezone, days, from_time, to_time, created_by, updated_by)
		VALUES ($1, $2, $3, $4, $5, $6, $7::jsonb, $8, $9, $10, $11, $12::jsonb, $13, $14, $15, $15) RETURNING ` + silenceColumns
	action := "create"
	if s.ID != 0 {
		action = "update"
		query = `UPDATE observability.observability_monitor_silences SET name = $3, monitor_id = $4, service = $5, host = $6, labels = $7::jsonb,
			starts_at = $8, ends_at = $9, repeats = $10, timezone = $11, days = $12::jsonb, from_time = $13, to_time = $14, updated_by = $15, updated_at = NOW()
			WHERE cluster = $1 AND project = $2 AND id = $16 RETURNING ` + silenceColumns
		args = append(args, s.ID)
	} else {
		var count int
		if err := tx.QueryRowContext(ctx, `SELECT COUNT(*) FROM observability.observability_monitor_silences WHERE cluster = $1 AND project = $2`, w.Cluster, w.Project).Scan(&count); err != nil {
			return Silence{}, err
		}
		if count >= maxSilences {
			return Silence{}, invalidSilence(fmt.Sprintf("this workspace already has %d silences", maxSilences))
		}
	}
	saved, err := scanSilence(tx.QueryRowContext(ctx, query, args...))
	if errors.Is(err, sql.ErrNoRows) {
		return Silence{}, ErrSilenceNotFound
	}
	if err != nil {
		return Silence{}, err
	}
	if err := auditSilence(ctx, tx, action, w, saved, by); err != nil {
		return Silence{}, err
	}
	saved.Active, saved.Until, saved.Next = saved.At(time.Now())
	return saved, tx.Commit()
}

func auditSilence(ctx context.Context, db notifyExecer, action string, w Workspace, s Silence, by string) error {
	details, err := json.Marshal(s)
	if err != nil {
		return err
	}
	_, err = db.ExecContext(ctx, `INSERT INTO observability.audit_events (domain, entity_id, action, actor, details)
		VALUES ('artemis-silence', $1, $2, $3, $4)`, clipText(fmt.Sprintf("%s:%d", w.Key(), s.ID), 255), action, by, string(details))
	return err
}

// DeleteSilence removes a silence, audited. What is firing under it is
// announced on the notifier's next turn.
func (a *SQLAdapter) DeleteSilence(ctx context.Context, w Workspace, id int64, by string) error {
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	gone, err := scanSilence(tx.QueryRowContext(ctx, `DELETE FROM observability.observability_monitor_silences
		WHERE cluster = $1 AND project = $2 AND id = $3 RETURNING `+silenceColumns, w.Cluster, w.Project, id))
	if errors.Is(err, sql.ErrNoRows) {
		return ErrSilenceNotFound
	}
	if err != nil {
		return err
	}
	if err := auditSilence(ctx, tx, "delete", w, gone, by); err != nil {
		return err
	}
	return tx.Commit()
}

// SilencedStillFiring lists the groups that are wrong now and whose newest
// message was silenced, as the change that would announce them.
func (a *SQLAdapter) SilencedStillFiring(ctx context.Context, now time.Time) (map[int64][]MonitorEvent, []Monitor, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT s.monitor_id, s.group_key, s.status, s.value, s.labels::text
		FROM observability.observability_monitor_states s
		WHERE s.status IN ('warn', 'critical') AND 'silenced' = (
			SELECT o.status FROM observability.observability_notify_outbox o
			WHERE o.monitor_id = s.monitor_id AND o.group_key = LEFT(s.group_key, 200) ORDER BY o.id DESC LIMIT 1)`)
	if err != nil {
		return nil, nil, err
	}
	defer rows.Close()
	events := map[int64][]MonitorEvent{}
	for rows.Next() {
		var (
			e      = MonitorEvent{From: MonitorOK, At: now}
			value  sql.NullFloat64
			labels string
		)
		if err := rows.Scan(&e.MonitorID, &e.Group, &e.To, &value, &labels); err != nil {
			return nil, nil, err
		}
		if value.Valid {
			e.Value = &value.Float64
		}
		e.Labels = decodeLabels(labels)
		events[e.MonitorID] = append(events[e.MonitorID], e)
	}
	if err := rows.Err(); err != nil || len(events) == 0 {
		return events, nil, err
	}
	monitors, err := a.enabledMonitors(ctx)
	return events, monitors, err
}

// UnheardAlerts names the channels (notifyTarget.key) for which every alert
// about a group since its last end was silenced: they need not hear of its end.
func (a *SQLAdapter) UnheardAlerts(ctx context.Context, monitor int64, group string) (map[string]bool, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT o.channel_id, o.team_id
		FROM observability.observability_notify_outbox o
		WHERE o.monitor_id = $1 AND o.group_key = $2 AND o.severity <> 'resolved' AND o.id > COALESCE((
			SELECT MAX(r.id) FROM observability.observability_notify_outbox r
			WHERE r.monitor_id = o.monitor_id AND r.group_key = o.group_key AND r.severity = 'resolved'
			AND r.channel_id = o.channel_id AND r.team_id = o.team_id), 0)
		GROUP BY o.channel_id, o.team_id HAVING BOOL_AND(o.status = 'silenced')`, monitor, group)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := map[string]bool{}
	for rows.Next() {
		var t notifyTarget
		if err := rows.Scan(&t.channelID, &t.team); err != nil {
			return nil, err
		}
		out[t.key()] = true
	}
	return out, rows.Err()
}

// PruneSilences forgets silences that ended before before.
func (a *SQLAdapter) PruneSilences(ctx context.Context, before time.Time) error {
	_, err := a.db.ExecContext(ctx, `DELETE FROM observability.observability_monitor_silences WHERE ends_at < $1`, before)
	return err
}
