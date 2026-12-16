package artemis

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"
)

func TestLongWindowsReadTheLongTermStore(t *testing.T) {
	c := &Client{base: "https://edge/query/prometheus"}
	if got := c.promBase(time.Now().Add(-7 * 24 * time.Hour)); got != c.base {
		t.Errorf("7d window read %s", got)
	}
	if got := c.promBase(time.Now().Add(-90 * 24 * time.Hour)); got != c.base+"/lt" {
		t.Errorf("90d window read %s", got)
	}
	if got := longestSelector(`sum(rate(x[5m])) / sum(increase(y[2160h]))`); got != 90*24*time.Hour {
		t.Errorf("longest selector = %s", got)
	}
}

func TestEventStoresAreAskedOnlyForWhatTheyKeep(t *testing.T) {
	end := time.Date(2026, 10, 27, 0, 0, 0, 0, time.UTC)
	if got := eventStart(end.Add(-90*24*time.Hour), end); !got.Equal(end.Add(-eventRetention)) {
		t.Errorf("start = %s", got)
	}
	if got := eventStart(end.Add(-time.Hour), end); !got.Equal(end.Add(-time.Hour)) {
		t.Errorf("short start moved to %s", got)
	}
	if got := capSelectors(`sum(count_over_time({a="b"} [2160h])) / sum(count_over_time({a="b"}[5m]))`, eventRetention); got != `sum(count_over_time({a="b"} [720h])) / sum(count_over_time({a="b"}[5m]))` {
		t.Errorf("capped = %s", got)
	}
}

// The metrics store keeps 30 days and refuses a longer range selector or
// subquery range with 422, so a 90-day Kubernetes page showed "This could not
// be loaded". Every metrics query is sent with its windows cut to 30 days.
func TestMetricWindowsAreCutToWhatTheStoreAnswers(t *testing.T) {
	var asked []string
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if err := r.ParseForm(); err != nil {
			t.Error(err)
		}
		asked = append(asked, r.URL.Path+" "+r.Form.Get("query"))
		w.Header().Set("Content-Type", "application/json")
		if strings.HasSuffix(r.URL.Path, "/query_range") {
			_, _ = w.Write([]byte(`{"status":"success","data":{"resultType":"matrix","result":[]}}`))
			return
		}
		_, _ = w.Write([]byte(`{"status":"success","data":{"resultType":"vector","result":[]}}`))
	}))
	defer srv.Close()
	c := &Client{base: srv.URL + "/query/prometheus", http: srv.Client()}
	now := time.Now()
	if _, err := c.Query(context.Background(), `sum(increase(x[2160h])) / sum(rate(y[5m])) + max_over_time((sum(z))[2160h:24h])`, now); err != nil {
		t.Fatal(err)
	}
	if _, err := c.QueryRange(context.Background(), `avg_over_time(probe_success[8760h])`, now.Add(-90*24*time.Hour), now, 24*time.Hour); err != nil {
		t.Fatal(err)
	}
	if _, err := c.Query(context.Background(), `sum(increase(x[720h])) + sum(increase(x[1h] offset 2160h))`, now); err != nil {
		t.Fatal(err)
	}
	want := []string{
		`/query/prometheus/lt/api/v1/query sum(increase(x[720h])) / sum(rate(y[5m])) + max_over_time((sum(z))[720h:24h])`,
		`/query/prometheus/lt/api/v1/query_range avg_over_time(probe_success[720h])`,
		`/query/prometheus/lt/api/v1/query sum(increase(x[720h])) + sum(increase(x[1h] offset 2160h))`,
	}
	if strings.Join(asked, "\n") != strings.Join(want, "\n") {
		t.Fatalf("asked\n%s\nwant\n%s", strings.Join(asked, "\n"), strings.Join(want, "\n"))
	}
}

// The metrics store evaluates at most 11000 points of a subquery; the
// deadlock counts read every minute failed a 15-day Database page whole.
func TestAgentCounterSubqueriesStayWithinTheStoresEvaluations(t *testing.T) {
	for _, c := range []struct {
		window time.Duration
		want   string
	}{
		{time.Hour, "[1h:1m]"},
		{24 * time.Hour, "[24h:1m]"},
		{7 * 24 * time.Hour, "[168h:2m]"},
		{15 * 24 * time.Hour, "[360h:3m]"},
		{30 * 24 * time.Hour, "[720h:5m]"},
		{90 * 24 * time.Hour, "[720h:5m]"},
	} {
		got := agentCounterIncrease(`pg_stat_database_deadlocks{cluster="a"}`, c.window)
		if !strings.Contains(got, c.want) {
			t.Errorf("%s: %s, want %s", c.window, got, c.want)
		}
		m := rangeSelector.FindStringSubmatch(got)
		window, step := longestSelector(got), time.Duration(0)
		if len(m) == 4 && m[3] != "" {
			step = longestSelector("[" + strings.TrimPrefix(m[3], ":") + "]")
		}
		if step == 0 || window/step > 11000 {
			t.Errorf("%s: %s evaluates %d points", c.window, got, window/max(step, 1))
		}
	}
}
