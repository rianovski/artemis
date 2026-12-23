package observability

import (
	"context"
	"encoding/base64"
	"log/slog"
	"strings"
	"sync"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// lazyArtemisQuerier builds the client on first use, so a certificate added to
// the store later is picked up without a restart. A failed build is retried at
// most once a minute.
type lazyArtemisQuerier struct {
	secret func(string) string
	mu     sync.Mutex
	client *artemis.Client
	tried  time.Time
	err    error
}

func (l *lazyArtemisQuerier) get(ctx context.Context) (*artemis.Client, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.client != nil {
		return l.client, nil
	}
	if !l.tried.IsZero() && time.Since(l.tried) < time.Minute {
		return nil, l.err
	}
	l.tried = time.Now()
	base := strings.TrimSpace(l.secret(QueryURLEnv))
	if base == "" {
		base = QueryDefaultURL
	}
	client, err := artemis.NewClient(base, pemValue(l.secret(QueryCertEnv)), pemValue(l.secret(QueryKeyEnv)))
	if err != nil {
		l.err = err
		slog.Default().WarnContext(ctx, "observability: metrics client not ready", slog.String("cause", err.Error()))
		return nil, err
	}
	l.client = client
	slog.Default().InfoContext(ctx, "observability: metrics client ready")
	return client, nil
}

func (l *lazyArtemisQuerier) Query(ctx context.Context, expr string, at time.Time) ([]artemis.Sample, error) {
	client, err := l.get(ctx)
	if err != nil {
		return nil, err
	}
	return client.Query(ctx, expr, at)
}

func (l *lazyArtemisQuerier) QueryRange(ctx context.Context, expr string, start, end time.Time, step time.Duration) ([]artemis.Series, error) {
	client, err := l.get(ctx)
	if err != nil {
		return nil, err
	}
	return client.QueryRange(ctx, expr, start, end, step)
}

// pemValue accepts a PEM as stored, or base64 of it (one line, for an .env).
func pemValue(value string) string {
	value = strings.TrimSpace(value)
	if value == "" || strings.Contains(value, "-----BEGIN") {
		return value
	}
	decoded, err := base64.StdEncoding.DecodeString(value)
	if err != nil {
		return value
	}
	return string(decoded)
}

// Loki and Tempo go through the same client: the lazy querier forwards them,
// so artemis.NewService sees a LogsTraces.
var (
	_ artemis.LogsTraces = (*lazyArtemisQuerier)(nil)
	_ artemis.Profiler   = (*lazyArtemisQuerier)(nil)
	_ artemis.Metadata   = (*lazyArtemisQuerier)(nil)
)

func (l *lazyArtemisQuerier) LabelNames(ctx context.Context, matchers []string, start, end time.Time) ([]string, error) {
	client, err := l.get(ctx)
	if err != nil {
		return nil, err
	}
	return client.LabelNames(ctx, matchers, start, end)
}

func (l *lazyArtemisQuerier) LabelValues(ctx context.Context, name string, matchers []string, start, end time.Time) ([]string, error) {
	client, err := l.get(ctx)
	if err != nil {
		return nil, err
	}
	return client.LabelValues(ctx, name, matchers, start, end)
}

func (l *lazyArtemisQuerier) LokiStreams(ctx context.Context, query string, start, end time.Time, limit int) ([]artemis.LogStream, error) {
	client, err := l.get(ctx)
	if err != nil {
		return nil, err
	}
	return client.LokiStreams(ctx, query, start, end, limit)
}

func (l *lazyArtemisQuerier) LokiMatrix(ctx context.Context, query string, start, end time.Time, step time.Duration) ([]artemis.Series, error) {
	client, err := l.get(ctx)
	if err != nil {
		return nil, err
	}
	return client.LokiMatrix(ctx, query, start, end, step)
}

func (l *lazyArtemisQuerier) LokiVector(ctx context.Context, query string, at time.Time) ([]artemis.Sample, error) {
	client, err := l.get(ctx)
	if err != nil {
		return nil, err
	}
	return client.LokiVector(ctx, query, at)
}

func (l *lazyArtemisQuerier) LokiLabelValues(ctx context.Context, name, selector string, start, end time.Time) ([]string, error) {
	client, err := l.get(ctx)
	if err != nil {
		return nil, err
	}
	return client.LokiLabelValues(ctx, name, selector, start, end)
}

func (l *lazyArtemisQuerier) TempoSpans(ctx context.Context, traceQL string, start, end time.Time, limit int) ([]artemis.SpanHit, error) {
	client, err := l.get(ctx)
	if err != nil {
		return nil, err
	}
	return client.TempoSpans(ctx, traceQL, start, end, limit)
}

func (l *lazyArtemisQuerier) TempoSearch(ctx context.Context, traceQL string, start, end time.Time, limit int) ([]artemis.TraceSummary, error) {
	client, err := l.get(ctx)
	if err != nil {
		return nil, err
	}
	return client.TempoSearch(ctx, traceQL, start, end, limit)
}

func (l *lazyArtemisQuerier) TempoTrace(ctx context.Context, traceID string, when artemis.TraceTime) (*artemis.OTLPTrace, error) {
	client, err := l.get(ctx)
	if err != nil {
		return nil, err
	}
	return client.TempoTrace(ctx, traceID, when)
}

func (l *lazyArtemisQuerier) TempoMetrics(ctx context.Context, traceQL string, start, end time.Time, step time.Duration) ([]artemis.Series, error) {
	client, err := l.get(ctx)
	if err != nil {
		return nil, err
	}
	return client.TempoMetrics(ctx, traceQL, start, end, step)
}

func (l *lazyArtemisQuerier) ProfileLabelValues(ctx context.Context, name, matcher string, start, end time.Time) ([]string, error) {
	client, err := l.get(ctx)
	if err != nil {
		return nil, err
	}
	return client.ProfileLabelValues(ctx, name, matcher, start, end)
}

func (l *lazyArtemisQuerier) ProfileSeries(ctx context.Context, profileType, selector, groupBy string, step time.Duration, start, end time.Time) ([]artemis.Series, error) {
	client, err := l.get(ctx)
	if err != nil {
		return nil, err
	}
	return client.ProfileSeries(ctx, profileType, selector, groupBy, step, start, end)
}

func (l *lazyArtemisQuerier) ProfileMerge(ctx context.Context, profileType, selector string, start, end time.Time, maxNodes int) (*artemis.Flamebearer, error) {
	client, err := l.get(ctx)
	if err != nil {
		return nil, err
	}
	return client.ProfileMerge(ctx, profileType, selector, start, end, maxNodes)
}
