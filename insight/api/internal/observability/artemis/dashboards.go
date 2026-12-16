package artemis

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"regexp"
	"strings"
	"time"
)

// Phase 7: custom dashboards. A dashboard belongs to a workspace and holds
// widgets, each a Metrics Explorer query; it is stored as JSON and drawn by
// running each widget's query, so a widget can never reach outside the
// workspace either.

// Widget is one panel of a dashboard. Metric widgets (line, stat, toplist,
// table) run Query; note shows Text; log_stream and trace_list run Search
// (the explorers' syntax). X, Y, W, H place it on a 12-column grid.
type Widget struct {
	Title  string      `json:"title"`
	Type   string      `json:"type"`
	Query  MetricQuery `json:"query"`
	Text   string      `json:"text,omitempty"`
	Search string      `json:"search,omitempty"`
	X      int         `json:"x"`
	Y      int         `json:"y"`
	W      int         `json:"w"`
	H      int         `json:"h"`
}

// DashboardVariable is a template variable ($service, $env, …): a metric
// label whose chosen value filters every widget.
type DashboardVariable struct {
	Name    string `json:"name"`
	Label   string `json:"label"`
	Default string `json:"default"`
}

// Dashboard is a saved set of widgets.
type Dashboard struct {
	ID        int64               `json:"id"`
	Name      string              `json:"name"`
	Widgets   []Widget            `json:"widgets"`
	Variables []DashboardVariable `json:"variables"`
	CreatedBy string              `json:"created_by"`
	UpdatedBy string              `json:"updated_by"`
	UpdatedAt time.Time           `json:"updated_at"`
}

var widgetTypes = []string{"line", "stat", "toplist", "table", "note", "log_stream", "trace_list"}

// metricWidgetTypes run a metric query.
var metricWidgetTypes = []string{"line", "stat", "toplist", "table"}

var variableName = regexp.MustCompile(`^[a-z][a-z0-9_]{0,31}$`)

const maxVariables = 6

// maxWidgets bounds a dashboard's queries per refresh.
const maxWidgets = 24

// ErrInvalidDashboard is a dashboard that fails validation.
var ErrInvalidDashboard = errors.New("artemis: invalid dashboard")

// ErrDashboardNotFound is a dashboard that does not exist in the workspace.
var ErrDashboardNotFound = errors.New("artemis: dashboard not found")

// Validate checks a dashboard's shape; queries are checked again when run.
func (d Dashboard) Validate() error {
	name := strings.TrimSpace(d.Name)
	if name == "" || len(name) > 120 || len(d.Widgets) > maxWidgets {
		return ErrInvalidDashboard
	}
	for _, w := range d.Widgets {
		if len(w.Title) > 120 || !contains(widgetTypes, w.Type) || len(w.Text) > 4000 {
			return ErrInvalidDashboard
		}
		if contains(metricWidgetTypes, w.Type) && w.Query.Validate() != nil {
			return ErrInvalidDashboard
		}
		if w.Type == "log_stream" || w.Type == "trace_list" {
			if _, err := ParseSearch(w.Search); err != nil {
				return ErrInvalidDashboard
			}
		}
		// A zero size is an older widget the page lays out by itself.
		if w.X < 0 || w.Y < 0 || w.W < 0 || w.H < 0 || w.X+w.W > 12 || w.W > 12 || w.H > 12 || w.Y > 200 {
			return ErrInvalidDashboard
		}
	}
	if len(d.Variables) > maxVariables {
		return ErrInvalidDashboard
	}
	seen := map[string]bool{}
	for _, v := range d.Variables {
		if !variableName.MatchString(v.Name) || seen[v.Name] || !labelNamePattern.MatchString(v.Label) || (v.Default != "" && !ValidLabel(v.Default)) {
			return ErrInvalidDashboard
		}
		seen[v.Name] = true
	}
	return nil
}

func scanDashboard(row interface{ Scan(...any) error }) (Dashboard, error) {
	var (
		d         Dashboard
		widgets   string
		variables string
	)
	if err := row.Scan(&d.ID, &d.Name, &widgets, &variables, &d.CreatedBy, &d.UpdatedBy, &d.UpdatedAt); err != nil {
		return d, err
	}
	d.Widgets = []Widget{}
	if err := json.Unmarshal([]byte(widgets), &d.Widgets); err != nil {
		d.Widgets = []Widget{}
	}
	d.Variables = []DashboardVariable{}
	if err := json.Unmarshal([]byte(variables), &d.Variables); err != nil {
		d.Variables = []DashboardVariable{}
	}
	return d, nil
}

const dashboardColumns = "id, name, widgets::text, variables::text, created_by, updated_by, updated_at"

// Dashboards lists a workspace's dashboards by name.
func (a *SQLAdapter) Dashboards(ctx context.Context, w Workspace) ([]Dashboard, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT `+dashboardColumns+` FROM observability.observability_dashboards
		WHERE cluster = $1 AND project = $2 ORDER BY LOWER(name), id`, w.Cluster, w.Project)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []Dashboard{}
	for rows.Next() {
		d, err := scanDashboard(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, d)
	}
	return out, rows.Err()
}

// DashboardByID returns one of the workspace's dashboards.
func (a *SQLAdapter) DashboardByID(ctx context.Context, w Workspace, id int64) (*Dashboard, error) {
	a.ensureSchema(ctx)
	d, err := scanDashboard(a.db.QueryRowContext(ctx, `SELECT `+dashboardColumns+` FROM observability.observability_dashboards
		WHERE cluster = $1 AND project = $2 AND id = $3`, w.Cluster, w.Project, id))
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrDashboardNotFound
	}
	if err != nil {
		return nil, err
	}
	return &d, nil
}

// SaveDashboard creates (ID 0) or replaces a dashboard and returns it.
func (a *SQLAdapter) SaveDashboard(ctx context.Context, w Workspace, d Dashboard, actor string) (*Dashboard, error) {
	if err := d.Validate(); err != nil {
		return nil, err
	}
	if d.Widgets == nil {
		d.Widgets = []Widget{}
	}
	if d.Variables == nil {
		d.Variables = []DashboardVariable{}
	}
	widgets, err := json.Marshal(d.Widgets)
	if err != nil {
		return nil, err
	}
	variables, err := json.Marshal(d.Variables)
	if err != nil {
		return nil, err
	}
	a.ensureSchema(ctx)
	name := strings.TrimSpace(d.Name)
	var row *sql.Row
	if d.ID == 0 {
		row = a.db.QueryRowContext(ctx, `INSERT INTO observability.observability_dashboards (cluster, project, name, widgets, variables, created_by, updated_by)
			VALUES ($1, $2, $3, $4::jsonb, $5::jsonb, $6, $6) RETURNING `+dashboardColumns, w.Cluster, w.Project, name, string(widgets), string(variables), actor)
	} else {
		row = a.db.QueryRowContext(ctx, `UPDATE observability.observability_dashboards SET name = $4, widgets = $5::jsonb, variables = $6::jsonb, updated_by = $7, updated_at = NOW()
			WHERE cluster = $1 AND project = $2 AND id = $3 RETURNING `+dashboardColumns, w.Cluster, w.Project, d.ID, name, string(widgets), string(variables), actor)
	}
	saved, err := scanDashboard(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrDashboardNotFound
	}
	if err != nil {
		return nil, err
	}
	return &saved, nil
}

// DeleteDashboard removes one of the workspace's dashboards.
func (a *SQLAdapter) DeleteDashboard(ctx context.Context, w Workspace, id int64) error {
	a.ensureSchema(ctx)
	result, err := a.db.ExecContext(ctx, `DELETE FROM observability.observability_dashboards WHERE cluster = $1 AND project = $2 AND id = $3`, w.Cluster, w.Project, id)
	if err != nil {
		return err
	}
	if n, _ := result.RowsAffected(); n == 0 {
		return ErrDashboardNotFound
	}
	return nil
}
