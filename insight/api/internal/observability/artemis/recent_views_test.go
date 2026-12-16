package artemis

import (
	"context"
	"testing"
	"time"

	"artemis-insight/internal/observability/pgtesting"
)

func TestRecentViewsKeepTheLatestOfEachView(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	ctx := context.Background()
	if _, err := db.ExecContext(ctx, `CREATE SCHEMA IF NOT EXISTS observability`); err != nil {
		t.Fatal(err)
	}
	for _, statement := range recentViewsSchema {
		if _, err := db.ExecContext(ctx, statement); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := db.ExecContext(ctx, `DELETE FROM observability.observability_recent_views WHERE cluster LIKE 'views-test%'`); err != nil {
		t.Fatal(err)
	}
	store := NewSQLAdapter(db)
	now := time.Now().UTC().Truncate(time.Second)
	a := Workspace{Cluster: "views-test-a", Project: "p"}
	b := Workspace{Cluster: "views-test-b", Project: "p"}
	for _, v := range []struct {
		w    Workspace
		siem bool
		at   time.Time
	}{{a, false, now.Add(-3 * time.Hour)}, {b, true, now.Add(-time.Hour)}, {a, false, now.Add(-time.Minute)}, {b, false, now.Add(-40 * 24 * time.Hour)}} {
		if err := store.RecordView(ctx, v.w, "1h", v.siem, v.at); err != nil {
			t.Fatal(err)
		}
	}
	views, err := store.RecentViews(ctx, now.Add(-24*time.Hour), 10)
	if err != nil {
		t.Fatal(err)
	}
	mine := []RecentView{}
	for _, v := range views {
		if v.Workspace == a || v.Workspace == b {
			mine = append(mine, v)
		}
	}
	if len(mine) != 2 || mine[0].Workspace != a || !mine[0].SeenAt.Equal(now.Add(-time.Minute)) || mine[1].Workspace != b || !mine[1].SIEM {
		t.Fatalf("views %+v: want a (seen a minute ago, once) then b with SIEM", mine)
	}
	var old int
	if err := db.QueryRowContext(ctx, `SELECT count(*) FROM observability.observability_recent_views WHERE cluster = 'views-test-b' AND siem = false`).Scan(&old); err != nil {
		t.Fatal(err)
	}
	if old != 0 {
		t.Fatal("a view older than recentViewsKeep was kept")
	}
}
