package artemis

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"strings"
	"time"
)

// Incidents (2026-12-17): the work of fixing a problem, kept next to the
// signals that found it. An incident belongs to a workspace, is opened by a
// person (often from a Home issue or an error), is acknowledged by whoever
// takes it, and is resolved once the problem is gone. Every change lands on
// its timeline, so the page can show who did what and how long each step took
// (time to acknowledge, time to resolve).

// Incident severities, worst first, and statuses in the order they happen.
var (
	IncidentSeverities = []string{"critical", "high", "medium", "low"}
	IncidentStatuses   = []string{"open", "acknowledged", "resolved"}
)

// IncidentEvent is one line of an incident's timeline.
type IncidentEvent struct {
	Time time.Time `json:"time"`
	By   string    `json:"by"`
	// Kind: opened, acknowledged, resolved, reopened, assigned, severity, note.
	Kind string `json:"kind"`
	Text string `json:"text,omitempty"`
}

// Incident is one problem being worked on.
type Incident struct {
	ID       int64  `json:"id"`
	Title    string `json:"title"`
	Service  string `json:"service"`
	Severity string `json:"severity"`
	Status   string `json:"status"`
	Assignee string `json:"assignee"`
	Summary  string `json:"summary"`
	// IssueID is the Home issue it was opened from, if any, so Home can say an
	// incident is already open for it.
	IssueID        string          `json:"issue_id,omitempty"`
	Timeline       []IncidentEvent `json:"timeline"`
	CreatedBy      string          `json:"created_by"`
	CreatedAt      time.Time       `json:"created_at"`
	UpdatedAt      time.Time       `json:"updated_at"`
	AcknowledgedAt *time.Time      `json:"acknowledged_at,omitempty"`
	ResolvedAt     *time.Time      `json:"resolved_at,omitempty"`
}

// IncidentChange is what a person changes on an incident: any of status,
// assignee and severity, and an optional note.
type IncidentChange struct {
	Status   *string `json:"status,omitempty"`
	Assignee *string `json:"assignee,omitempty"`
	Severity *string `json:"severity,omitempty"`
	Note     string  `json:"note,omitempty"`
}

var (
	// ErrInvalidIncident is an incident or a change that fails validation.
	ErrInvalidIncident = errors.New("artemis: invalid incident")
	// ErrIncidentNotFound is an incident that does not exist in the workspace.
	ErrIncidentNotFound = errors.New("artemis: incident not found")
)

const (
	maxIncidentTitle    = 255
	maxIncidentText     = 4000
	maxIncidentName     = 255
	maxIncidentNote     = 2000
	maxIncidentTimeline = 200
	maxIncidentsListed  = 300
)

// ValidateNew checks an incident before it is opened.
func (in Incident) ValidateNew() error {
	title := strings.TrimSpace(in.Title)
	if title == "" || len(title) > maxIncidentTitle || len(strings.TrimSpace(in.Service)) > maxIncidentName ||
		!contains(IncidentSeverities, in.Severity) || len(in.Summary) > maxIncidentText ||
		len(strings.TrimSpace(in.Assignee)) > maxIncidentName || len(in.IssueID) > 64 {
		return ErrInvalidIncident
	}
	return nil
}

// NewIncident is the incident as it is stored when opened: trimmed, open,
// with its first timeline line.
func NewIncident(in Incident, actor string, now time.Time) (Incident, error) {
	if err := in.ValidateNew(); err != nil {
		return Incident{}, err
	}
	out := Incident{
		Title: strings.TrimSpace(in.Title), Service: strings.TrimSpace(in.Service), Severity: in.Severity, Status: "open",
		Assignee: strings.TrimSpace(in.Assignee), Summary: strings.TrimSpace(in.Summary), IssueID: strings.TrimSpace(in.IssueID),
		CreatedBy: actor, CreatedAt: now, UpdatedAt: now,
		Timeline: []IncidentEvent{{Time: now, By: actor, Kind: "opened", Text: in.Severity}},
	}
	if out.Assignee != "" {
		out.Timeline = append(out.Timeline, IncidentEvent{Time: now, By: actor, Kind: "assigned", Text: out.Assignee})
	}
	return out, nil
}

// ApplyIncidentChange changes an incident in place and writes each change to
// its timeline. A change that changes nothing is invalid, so a double click
// does not add a line twice.
func ApplyIncidentChange(in *Incident, ch IncidentChange, actor string, now time.Time) error {
	note := strings.TrimSpace(ch.Note)
	if len(note) > maxIncidentNote {
		return ErrInvalidIncident
	}
	var events []IncidentEvent
	if ch.Severity != nil && *ch.Severity != in.Severity {
		if !contains(IncidentSeverities, *ch.Severity) {
			return ErrInvalidIncident
		}
		events = append(events, IncidentEvent{Time: now, By: actor, Kind: "severity", Text: *ch.Severity})
		in.Severity = *ch.Severity
	}
	if ch.Assignee != nil {
		who := strings.TrimSpace(*ch.Assignee)
		if len(who) > maxIncidentName {
			return ErrInvalidIncident
		}
		if who != in.Assignee {
			events = append(events, IncidentEvent{Time: now, By: actor, Kind: "assigned", Text: who})
			in.Assignee = who
		}
	}
	if ch.Status != nil && *ch.Status != in.Status {
		switch *ch.Status {
		case "acknowledged":
			if in.Status != "open" {
				return ErrInvalidIncident
			}
			if in.AcknowledgedAt == nil {
				at := now
				in.AcknowledgedAt = &at
			}
			// Whoever takes it owns it, unless someone already does.
			if in.Assignee == "" && actor != "" {
				in.Assignee = actor
				events = append(events, IncidentEvent{Time: now, By: actor, Kind: "assigned", Text: actor})
			}
			events = append(events, IncidentEvent{Time: now, By: actor, Kind: "acknowledged"})
		case "resolved":
			at := now
			in.ResolvedAt = &at
			// Resolving skips acknowledging: it counts as taken when it was fixed.
			if in.AcknowledgedAt == nil {
				in.AcknowledgedAt = &at
			}
			events = append(events, IncidentEvent{Time: now, By: actor, Kind: "resolved"})
		case "open":
			in.ResolvedAt = nil
			events = append(events, IncidentEvent{Time: now, By: actor, Kind: "reopened"})
		default:
			return ErrInvalidIncident
		}
		in.Status = *ch.Status
	}
	if note != "" {
		events = append(events, IncidentEvent{Time: now, By: actor, Kind: "note", Text: note})
	}
	if len(events) == 0 || len(in.Timeline)+len(events) > maxIncidentTimeline {
		return ErrInvalidIncident
	}
	in.Timeline = append(in.Timeline, events...)
	in.UpdatedAt = now
	return nil
}

// incidentSchema is the incidents table, run with the rest of Schema.
var incidentSchema = []string{
	`CREATE TABLE IF NOT EXISTS observability.observability_incidents (
		id BIGSERIAL PRIMARY KEY,
		cluster VARCHAR(253) NOT NULL,
		project VARCHAR(253) NOT NULL,
		title VARCHAR(255) NOT NULL,
		service VARCHAR(255) NOT NULL DEFAULT '',
		severity VARCHAR(16) NOT NULL,
		status VARCHAR(16) NOT NULL,
		assignee VARCHAR(255) NOT NULL DEFAULT '',
		summary TEXT NOT NULL DEFAULT '',
		issue_id VARCHAR(64) NOT NULL DEFAULT '',
		timeline JSONB NOT NULL DEFAULT '[]'::jsonb,
		created_by VARCHAR(255) NOT NULL DEFAULT '',
		created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		acknowledged_at TIMESTAMP WITH TIME ZONE,
		resolved_at TIMESTAMP WITH TIME ZONE
	);`,
	`CREATE INDEX IF NOT EXISTS observability_incidents_workspace_idx
		ON observability.observability_incidents (cluster, project, status, created_at DESC);`,
}

const incidentColumns = "id, title, service, severity, status, assignee, summary, issue_id, timeline::text, created_by, created_at, updated_at, acknowledged_at, resolved_at"

func scanIncident(row interface{ Scan(...any) error }) (Incident, error) {
	var (
		in       Incident
		timeline string
		acked    sql.NullTime
		resolved sql.NullTime
	)
	if err := row.Scan(&in.ID, &in.Title, &in.Service, &in.Severity, &in.Status, &in.Assignee, &in.Summary, &in.IssueID, &timeline,
		&in.CreatedBy, &in.CreatedAt, &in.UpdatedAt, &acked, &resolved); err != nil {
		return in, err
	}
	in.Timeline = []IncidentEvent{}
	if err := json.Unmarshal([]byte(timeline), &in.Timeline); err != nil {
		in.Timeline = []IncidentEvent{}
	}
	if acked.Valid {
		in.AcknowledgedAt = &acked.Time
	}
	if resolved.Valid {
		in.ResolvedAt = &resolved.Time
	}
	return in, nil
}

// Incidents lists a workspace's incidents: every unresolved one, then the
// most recently opened resolved ones.
func (a *SQLAdapter) Incidents(ctx context.Context, w Workspace) ([]Incident, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT `+incidentColumns+` FROM observability.observability_incidents
		WHERE cluster = $1 AND project = $2
		ORDER BY (status = 'resolved'), created_at DESC, id DESC LIMIT $3`, w.Cluster, w.Project, maxIncidentsListed)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []Incident{}
	for rows.Next() {
		in, err := scanIncident(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, in)
	}
	return out, rows.Err()
}

// IncidentByID returns one of the workspace's incidents.
func (a *SQLAdapter) IncidentByID(ctx context.Context, w Workspace, id int64) (*Incident, error) {
	a.ensureSchema(ctx)
	in, err := scanIncident(a.db.QueryRowContext(ctx, `SELECT `+incidentColumns+` FROM observability.observability_incidents
		WHERE cluster = $1 AND project = $2 AND id = $3`, w.Cluster, w.Project, id))
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrIncidentNotFound
	}
	if err != nil {
		return nil, err
	}
	return &in, nil
}

// CreateIncident opens an incident and returns it.
func (a *SQLAdapter) CreateIncident(ctx context.Context, w Workspace, in Incident, actor string) (*Incident, error) {
	opened, err := NewIncident(in, actor, time.Now().UTC())
	if err != nil {
		return nil, err
	}
	timeline, err := json.Marshal(opened.Timeline)
	if err != nil {
		return nil, err
	}
	a.ensureSchema(ctx)
	saved, err := scanIncident(a.db.QueryRowContext(ctx, `INSERT INTO observability.observability_incidents
		(cluster, project, title, service, severity, status, assignee, summary, issue_id, timeline, created_by, created_at, updated_at)
		VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10::jsonb, $11, $12, $12) RETURNING `+incidentColumns,
		w.Cluster, w.Project, opened.Title, opened.Service, opened.Severity, opened.Status, opened.Assignee, opened.Summary, opened.IssueID,
		string(timeline), actor, opened.CreatedAt))
	if err != nil {
		return nil, err
	}
	return &saved, nil
}

// UpdateIncident applies a change under a row lock, so two people acting at
// once both land on the timeline.
func (a *SQLAdapter) UpdateIncident(ctx context.Context, w Workspace, id int64, ch IncidentChange, actor string) (*Incident, error) {
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, err
	}
	defer func() { _ = tx.Rollback() }()
	in, err := scanIncident(tx.QueryRowContext(ctx, `SELECT `+incidentColumns+` FROM observability.observability_incidents
		WHERE cluster = $1 AND project = $2 AND id = $3 FOR UPDATE`, w.Cluster, w.Project, id))
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrIncidentNotFound
	}
	if err != nil {
		return nil, err
	}
	if err := ApplyIncidentChange(&in, ch, actor, time.Now().UTC()); err != nil {
		return nil, err
	}
	timeline, err := json.Marshal(in.Timeline)
	if err != nil {
		return nil, err
	}
	saved, err := scanIncident(tx.QueryRowContext(ctx, `UPDATE observability.observability_incidents
		SET severity = $4, status = $5, assignee = $6, timeline = $7::jsonb, updated_at = $8, acknowledged_at = $9, resolved_at = $10
		WHERE cluster = $1 AND project = $2 AND id = $3 RETURNING `+incidentColumns,
		w.Cluster, w.Project, id, in.Severity, in.Status, in.Assignee, string(timeline), in.UpdatedAt, in.AcknowledgedAt, in.ResolvedAt))
	if err != nil {
		return nil, err
	}
	if err := tx.Commit(); err != nil {
		return nil, err
	}
	return &saved, nil
}
