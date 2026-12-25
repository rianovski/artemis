package artemis

import (
	"bytes"
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"time"
)

// Phase 9: saved views and notebooks. Both belong to a workspace and store
// only what the page asks for (a filter, a query), never data: everything is
// read again through the same workspace-scoped queries when opened.

// SavedViewPages are the pages a view can be saved on.
var SavedViewPages = []string{"logs", "traces", "metrics"}

// legacySavedViewPages are pages removed in phase 11.0 whose views now open
// in the explorer that took them over (Datadog has them as explorer tabs).
// Their rows are left as they are and translated when listed.
var legacySavedViewPages = map[string][]string{"logs": {"log-patterns", "log-analytics"}, "traces": {"trace-analytics"}}

// searchQuote writes one search value, quoted when it holds a space; the
// syntax has no escape for a quote, so quotes are dropped.
func searchQuote(value string) string {
	value = strings.TrimSpace(strings.ReplaceAll(value, `"`, ""))
	if strings.ContainsAny(value, " \t") {
		return `"` + value + `"`
	}
	return value
}

// legacyViewState turns a removed page's filter into the explorer's state:
// the old service/level/text filter becomes search terms and the page
// becomes the matching visualisation. A state that already has a
// visualisation is returned unchanged.
func legacyViewState(page string, state json.RawMessage) json.RawMessage {
	var old map[string]any
	if json.Unmarshal(state, &old) != nil || old == nil {
		return state
	}
	if _, done := old["viz"]; done {
		return state
	}
	text := func(key string) string { v, _ := old[key].(string); return strings.TrimSpace(v) }
	parts := []string{}
	if v := text("search"); v != "" {
		parts = append(parts, v)
	}
	for _, key := range []string{"service", "level"} {
		if v := text(key); v != "" {
			parts = append(parts, key+":"+searchQuote(v))
		}
	}
	if v := text("q"); v != "" {
		parts = append(parts, searchQuote(v))
	}
	out := map[string]any{}
	if len(parts) > 0 {
		out["search"] = strings.Join(parts, " ")
	}
	switch page {
	case "log-patterns":
		out["viz"] = "patterns"
	case "log-analytics":
		out["viz"] = "timeseries"
		if v := text("group_by"); v != "" {
			out["group_by"] = v
		}
	case "trace-analytics":
		out["viz"] = "timeseries"
		for _, key := range []string{"group_by", "measure"} {
			if v := text(key); v != "" {
				out[key] = v
			}
		}
	}
	encoded, err := json.Marshal(out)
	if err != nil {
		return state
	}
	return encoded
}

// ValidSavedViewPage reports whether views can be saved on page.
func ValidSavedViewPage(page string) bool { return contains(SavedViewPages, page) }

// SavedView is a named filter of one page.
type SavedView struct {
	ID        int64           `json:"id"`
	Page      string          `json:"page"`
	Name      string          `json:"name"`
	State     json.RawMessage `json:"state"`
	Shared    bool            `json:"shared"`
	CreatedBy string          `json:"created_by"`
	UpdatedAt time.Time       `json:"updated_at"`
}

// ErrInvalidSavedView is a view that fails validation.
var ErrInvalidSavedView = errors.New("artemis: invalid saved view")

// ErrSavedViewNotFound is a view that does not exist in the workspace, or
// another person's unshared one.
var ErrSavedViewNotFound = errors.New("artemis: saved view not found")

// Validate checks a view: a known page, a name, and a small JSON object.
func (v SavedView) Validate() error {
	name := strings.TrimSpace(v.Name)
	state := bytes.TrimSpace(v.State)
	if !contains(SavedViewPages, v.Page) || name == "" || len(name) > 120 || len(state) > 4096 || len(state) == 0 || state[0] != '{' || !json.Valid(state) {
		return ErrInvalidSavedView
	}
	return nil
}

const savedViewColumns = "id, page, name, state::text, shared, created_by, updated_at"

func scanSavedView(row interface{ Scan(...any) error }) (SavedView, error) {
	var (
		v     SavedView
		state string
	)
	err := row.Scan(&v.ID, &v.Page, &v.Name, &state, &v.Shared, &v.CreatedBy, &v.UpdatedAt)
	v.State = json.RawMessage(state)
	return v, err
}

// SavedViews lists a page's views the person may use: their own and shared ones.
func (a *SQLAdapter) SavedViews(ctx context.Context, w Workspace, page, person string) ([]SavedView, error) {
	a.ensureSchema(ctx)
	args := []any{w.Cluster, w.Project, person}
	marks := []string{}
	for _, p := range append([]string{page}, legacySavedViewPages[page]...) {
		args = append(args, p)
		marks = append(marks, fmt.Sprintf("$%d", len(args)))
	}
	rows, err := a.db.QueryContext(ctx, `SELECT `+savedViewColumns+` FROM observability.observability_saved_views
		WHERE cluster = $1 AND project = $2 AND page IN (`+strings.Join(marks, ", ")+`) AND (shared OR created_by = $3)
		ORDER BY LOWER(name), id`, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []SavedView{}
	for rows.Next() {
		v, err := scanSavedView(rows)
		if err != nil {
			return nil, err
		}
		if v.Page != page {
			v.State, v.Page = legacyViewState(v.Page, v.State), page
		}
		out = append(out, v)
	}
	return out, rows.Err()
}

// SavedViewByID returns one view the person may see.
func (a *SQLAdapter) SavedViewByID(ctx context.Context, w Workspace, id int64, person string) (*SavedView, error) {
	a.ensureSchema(ctx)
	v, err := scanSavedView(a.db.QueryRowContext(ctx, `SELECT `+savedViewColumns+` FROM observability.observability_saved_views
		WHERE cluster = $1 AND project = $2 AND id = $3 AND (shared OR created_by = $4)`, w.Cluster, w.Project, id, person))
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrSavedViewNotFound
	}
	if err != nil {
		return nil, err
	}
	return &v, nil
}

// SaveSavedView creates (ID 0) or replaces a view and returns it.
func (a *SQLAdapter) SaveSavedView(ctx context.Context, w Workspace, v SavedView, actor string) (*SavedView, error) {
	if err := v.Validate(); err != nil {
		return nil, err
	}
	a.ensureSchema(ctx)
	name, state := strings.TrimSpace(v.Name), string(bytes.TrimSpace(v.State))
	var row *sql.Row
	if v.ID == 0 {
		row = a.db.QueryRowContext(ctx, `INSERT INTO observability.observability_saved_views (cluster, project, page, name, state, shared, created_by)
			VALUES ($1, $2, $3, $4, $5::jsonb, $6, $7) RETURNING `+savedViewColumns, w.Cluster, w.Project, v.Page, name, state, v.Shared, actor)
	} else {
		row = a.db.QueryRowContext(ctx, `UPDATE observability.observability_saved_views SET name = $4, state = $5::jsonb, shared = $6, updated_at = NOW()
			WHERE cluster = $1 AND project = $2 AND id = $3 RETURNING `+savedViewColumns, w.Cluster, w.Project, v.ID, name, state, v.Shared)
	}
	saved, err := scanSavedView(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrSavedViewNotFound
	}
	if err != nil {
		return nil, err
	}
	return &saved, nil
}

// DeleteSavedView removes one view of the workspace.
func (a *SQLAdapter) DeleteSavedView(ctx context.Context, w Workspace, id int64) error {
	a.ensureSchema(ctx)
	result, err := a.db.ExecContext(ctx, `DELETE FROM observability.observability_saved_views WHERE cluster = $1 AND project = $2 AND id = $3`, w.Cluster, w.Project, id)
	if err != nil {
		return err
	}
	if n, _ := result.RowsAffected(); n == 0 {
		return ErrSavedViewNotFound
	}
	return nil
}

// NotebookCell is one block of a notebook: text, or a live query.
type NotebookCell struct {
	Type      string       `json:"type"` // text, metric, logs, traces
	Text      string       `json:"text,omitempty"`
	ChartType string       `json:"chart_type,omitempty"` // line, stat, toplist (metric)
	Query     *MetricQuery `json:"query,omitempty"`
	Service   string       `json:"service,omitempty"`  // logs, traces
	Level     string       `json:"level,omitempty"`    // logs
	Search    string       `json:"search,omitempty"`   // logs
	Errors    bool         `json:"errors,omitempty"`   // traces
	MinMs     int          `json:"min_ms,omitempty"`   // traces
	TraceID   string       `json:"trace_id,omitempty"` // logs
}

// Notebook is an investigation: cells read in order, each query re-run live.
type Notebook struct {
	ID        int64          `json:"id"`
	Title     string         `json:"title"`
	Cells     []NotebookCell `json:"cells"`
	CreatedBy string         `json:"created_by"`
	UpdatedBy string         `json:"updated_by"`
	UpdatedAt time.Time      `json:"updated_at"`
}

// maxCells bounds a notebook's queries per refresh.
const maxCells = 40

// ErrInvalidNotebook is a notebook that fails validation.
var ErrInvalidNotebook = errors.New("artemis: invalid notebook")

// ErrNotebookNotFound is a notebook that does not exist in the workspace.
var ErrNotebookNotFound = errors.New("artemis: notebook not found")

// Validate checks every cell the way its page checks the same filter.
func (n Notebook) Validate() error {
	title := strings.TrimSpace(n.Title)
	if title == "" || len(title) > 160 || len(n.Cells) > maxCells {
		return ErrInvalidNotebook
	}
	for _, c := range n.Cells {
		switch c.Type {
		case "text":
			if len(c.Text) > 8000 {
				return ErrInvalidNotebook
			}
		case "metric":
			if c.Query == nil || c.Query.Validate() != nil || !contains(widgetTypes, c.ChartType) || len(c.Text) > 200 {
				return ErrInvalidNotebook
			}
		case "logs":
			if (LogFilter{Service: c.Service, Level: c.Level, Text: c.Search, TraceID: c.TraceID}).Validate() != nil || len(c.Text) > 200 {
				return ErrInvalidNotebook
			}
		case "traces":
			if (c.Service != "" && !ValidLabel(c.Service)) || c.MinMs < 0 || c.MinMs > 600000 || len(c.Text) > 200 {
				return ErrInvalidNotebook
			}
		default:
			return ErrInvalidNotebook
		}
	}
	return nil
}

// Blocks is the kind of each cell in order, for a list that shows what a
// notebook holds without sending its content.
func (n Notebook) Blocks() []string {
	out := make([]string, 0, len(n.Cells))
	for _, c := range n.Cells {
		out = append(out, c.Type)
	}
	return out
}

// excerptRunes bounds how much of a note the list carries per notebook.
const excerptRunes = 400

// Excerpt is the start of the first note that is not empty.
func (n Notebook) Excerpt() string {
	for _, c := range n.Cells {
		if text := strings.TrimSpace(c.Text); c.Type == "text" && text != "" {
			if runes := []rune(text); len(runes) > excerptRunes {
				return string(runes[:excerptRunes])
			}
			return text
		}
	}
	return ""
}

const notebookColumns = "id, title, cells::text, created_by, updated_by, updated_at"

func scanNotebook(row interface{ Scan(...any) error }) (Notebook, error) {
	var (
		n     Notebook
		cells string
	)
	if err := row.Scan(&n.ID, &n.Title, &cells, &n.CreatedBy, &n.UpdatedBy, &n.UpdatedAt); err != nil {
		return n, err
	}
	n.Cells = []NotebookCell{}
	if err := json.Unmarshal([]byte(cells), &n.Cells); err != nil {
		n.Cells = []NotebookCell{}
	}
	return n, nil
}

// Notebooks lists a workspace's notebooks, most recently changed first.
func (a *SQLAdapter) Notebooks(ctx context.Context, w Workspace) ([]Notebook, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT `+notebookColumns+` FROM observability.observability_notebooks
		WHERE cluster = $1 AND project = $2 ORDER BY updated_at DESC, id DESC`, w.Cluster, w.Project)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []Notebook{}
	for rows.Next() {
		n, err := scanNotebook(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, n)
	}
	return out, rows.Err()
}

// NotebookByID returns one of the workspace's notebooks.
func (a *SQLAdapter) NotebookByID(ctx context.Context, w Workspace, id int64) (*Notebook, error) {
	a.ensureSchema(ctx)
	n, err := scanNotebook(a.db.QueryRowContext(ctx, `SELECT `+notebookColumns+` FROM observability.observability_notebooks
		WHERE cluster = $1 AND project = $2 AND id = $3`, w.Cluster, w.Project, id))
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotebookNotFound
	}
	if err != nil {
		return nil, err
	}
	return &n, nil
}

// SaveNotebook creates (ID 0) or replaces a notebook and returns it.
func (a *SQLAdapter) SaveNotebook(ctx context.Context, w Workspace, n Notebook, actor string) (*Notebook, error) {
	if err := n.Validate(); err != nil {
		return nil, err
	}
	if n.Cells == nil {
		n.Cells = []NotebookCell{}
	}
	cells, err := json.Marshal(n.Cells)
	if err != nil {
		return nil, err
	}
	a.ensureSchema(ctx)
	title := strings.TrimSpace(n.Title)
	var row *sql.Row
	if n.ID == 0 {
		row = a.db.QueryRowContext(ctx, `INSERT INTO observability.observability_notebooks (cluster, project, title, cells, created_by, updated_by)
			VALUES ($1, $2, $3, $4::jsonb, $5, $5) RETURNING `+notebookColumns, w.Cluster, w.Project, title, string(cells), actor)
	} else {
		row = a.db.QueryRowContext(ctx, `UPDATE observability.observability_notebooks SET title = $4, cells = $5::jsonb, updated_by = $6, updated_at = NOW()
			WHERE cluster = $1 AND project = $2 AND id = $3 RETURNING `+notebookColumns, w.Cluster, w.Project, n.ID, title, string(cells), actor)
	}
	saved, err := scanNotebook(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotebookNotFound
	}
	if err != nil {
		return nil, err
	}
	return &saved, nil
}

// DeleteNotebook removes one of the workspace's notebooks.
func (a *SQLAdapter) DeleteNotebook(ctx context.Context, w Workspace, id int64) error {
	a.ensureSchema(ctx)
	result, err := a.db.ExecContext(ctx, `DELETE FROM observability.observability_notebooks WHERE cluster = $1 AND project = $2 AND id = $3`, w.Cluster, w.Project, id)
	if err != nil {
		return err
	}
	if n, _ := result.RowsAffected(); n == 0 {
		return ErrNotebookNotFound
	}
	return nil
}
