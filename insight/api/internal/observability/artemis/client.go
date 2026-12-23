// Package artemis reads the metrics Artemis (the on-premises observability
// platform that replaces Datadog) collects, for Artemis Insight's Observability
// module. It only reads: Artemis's agents and hub collect and store, this
// package queries the hub's Prometheus through a read-only route.
//
// The route is https://platform.example.com/query/prometheus/: the edge
// requires a client certificate from the Artemis CA, and artemis-hub/artemis-query-proxy
// forwards only the Prometheus query API, only for the query client certificate.
// Nothing outside this package builds PromQL: callers name a query and pass
// labels that were checked against what discovery returned.
package artemis

import (
	"context"
	"crypto/tls"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"regexp"
	"strconv"
	"strings"
	"time"
)

// ErrNotConfigured means the client certificate or URL is not set.
var ErrNotConfigured = errors.New("artemis: query route is not configured")

// ErrUnavailable is any failure to get an answer: transport, status, or a
// response Prometheus marked as an error. The cause is in the wrapped error,
// for the log only.
var ErrUnavailable = errors.New("artemis: metrics are unavailable")

const maxResponseBytes = 16 << 20

// Sample is one series of an instant query.
type Sample struct {
	Labels map[string]string
	Value  float64
}

// Point is one value of a range query, Unix seconds.
type Point struct {
	T int64   `json:"t"`
	V float64 `json:"v"`
}

// Series is one series of a range query.
type Series struct {
	Labels map[string]string
	Points []Point
	// Exemplars are traces Tempo's metrics query counted in this series;
	// Prometheus series have none.
	Exemplars []Exemplar `json:"-"`
}

// Exemplar is one trace a metrics point was counted from.
type Exemplar struct {
	TraceID string
	T       int64
}

// Querier is what Service needs from Prometheus; Client is the real one.
type Querier interface {
	Query(ctx context.Context, expr string, at time.Time) ([]Sample, error)
	QueryRange(ctx context.Context, expr string, start, end time.Time, step time.Duration) ([]Series, error)
}

// Client queries Prometheus's HTTP API over mutual TLS, and Loki and Tempo
// through the same route (…/query/loki, …/query/tempo beside …/query/prometheus).
type Client struct {
	base string
	http *http.Client
}

// Raw samples stay rawRetention in the hub's Prometheus (30 days, with a day
// of margin); a window reaching further back is sent to …/query/prometheus/lt,
// once a long-term store. Since 2026-11-30 that route reads the same metrics
// store (Artemis) through the hub's legacy shim. Logs, traces and profiles are
// kept at most eventRetention: the stores' own ceiling, which an administrator
// can shorten on Manage Observability › Hub (a shorter setting only means older
// windows are empty).
//
// metricSelectorMax is the longest range selector or subquery range the
// metrics store answers: it keeps metrics 30 days and refuses a longer window
// ("range selector exceeds 30 days", status 422). A longer window holds nothing
// more, so a 90-day, 180-day or 1-year range asks for these 30 days instead of
// failing.
const (
	rawRetention      = 29 * 24 * time.Hour
	eventRetention    = 30 * 24 * time.Hour
	metricSelectorMax = 30 * 24 * time.Hour
)

// promBase is the Prometheus route for a window starting at start.
func (c *Client) promBase(start time.Time) string {
	if time.Since(start) > rawRetention {
		return c.base + "/lt"
	}
	return c.base
}

// rangeSelector matches a range selector or a subquery's range ([1h], [7d:5m]).
var rangeSelector = regexp.MustCompile(`\[(\d+)([smhdw])(:[^\]]*)?\]`)

var selectorUnits = map[string]time.Duration{"s": time.Second, "m": time.Minute, "h": time.Hour, "d": 24 * time.Hour, "w": 7 * 24 * time.Hour}

// longestSelector is the longest range selector ([…]) in expr.
func longestSelector(expr string) time.Duration {
	var longest time.Duration
	for _, m := range rangeSelector.FindAllStringSubmatch(expr, -1) {
		n, err := strconv.ParseInt(m[1], 10, 64)
		if err != nil {
			continue
		}
		if d := time.Duration(n) * selectorUnits[m[2]]; d > longest {
			longest = d
		}
	}
	return longest
}

// capSelectors shortens every range selector in expr to at most max, so a
// long range asks the log store only for what it keeps.
func capSelectors(expr string, max time.Duration) string {
	return rangeSelector.ReplaceAllStringFunc(expr, func(sel string) string {
		if longestSelector(sel) > max {
			return "[" + promDuration(max) + rangeSelector.FindStringSubmatch(sel)[3] + "]"
		}
		return sel
	})
}

// eventStart moves start up to the oldest data logs, traces and profiles keep.
func eventStart(start, end time.Time) time.Time {
	if oldest := end.Add(-eventRetention); start.Before(oldest) {
		return oldest
	}
	return start
}

// sibling is the route of another backend beside Prometheus's.
func (c *Client) sibling(backend string) string {
	return strings.TrimSuffix(c.base, "/prometheus") + "/" + backend
}

// NewClient builds a client for baseURL (the route up to, not including,
// /api/v1) with the PEM client certificate and key. The server certificate is
// checked against the system roots.
func NewClient(baseURL, certPEM, keyPEM string) (*Client, error) {
	baseURL = strings.TrimRight(strings.TrimSpace(baseURL), "/")
	if baseURL == "" || strings.TrimSpace(certPEM) == "" || strings.TrimSpace(keyPEM) == "" {
		return nil, ErrNotConfigured
	}
	parsed, err := url.Parse(baseURL)
	if err != nil || parsed.Scheme != "https" || parsed.Host == "" {
		return nil, fmt.Errorf("%w: base URL must be https", ErrNotConfigured)
	}
	pair, err := tls.X509KeyPair([]byte(certPEM), []byte(keyPEM))
	if err != nil {
		return nil, fmt.Errorf("%w: client certificate: %v", ErrNotConfigured, err)
	}
	transport := http.DefaultTransport.(*http.Transport).Clone()
	transport.TLSClientConfig = &tls.Config{MinVersion: tls.VersionTLS12, Certificates: []tls.Certificate{pair}}
	// One page asks for a dozen series at once; keep their connections for
	// the next page instead of a new TLS handshake each.
	transport.MaxIdleConnsPerHost = 32
	return &Client{base: baseURL, http: &http.Client{Transport: transport, Timeout: 30 * time.Second}}, nil
}

type apiResponse struct {
	Status    string `json:"status"`
	ErrorType string `json:"errorType"`
	Error     string `json:"error"`
	Data      struct {
		ResultType string            `json:"resultType"`
		Result     []json.RawMessage `json:"result"`
	} `json:"data"`
}

// retryDelay is the pause before the one retry do makes.
var retryDelay = 300 * time.Millisecond

// retryable reports whether an answer is a gateway failure on the way to the
// hub (edge or query proxy), not an answer from the store itself.
func retryable(status int) bool {
	return status == http.StatusBadGateway || status == http.StatusServiceUnavailable || status == http.StatusGatewayTimeout
}

// do sends a request and returns the body of a 200 answer. Every request to
// the hub is a read (the POSTs carry PromQL or Pyroscope selections), so a
// transport error or a gateway failure is retried once: a restarting store or
// a briefly saturated proxy then costs a slower page instead of a failed one.
func (c *Client) do(request *http.Request) ([]byte, int, error) {
	response, err := c.http.Do(request)
	if (err != nil || retryable(response.StatusCode)) && request.Context().Err() == nil {
		if again, ok := rewound(request); ok {
			if err == nil {
				io.Copy(io.Discard, io.LimitReader(response.Body, 64<<10))
				response.Body.Close()
			}
			select {
			case <-request.Context().Done():
				return nil, 0, fmt.Errorf("%w: %v", ErrUnavailable, request.Context().Err())
			case <-time.After(retryDelay):
			}
			response, err = c.http.Do(again)
		}
	}
	if err != nil {
		return nil, 0, fmt.Errorf("%w: %v", ErrUnavailable, err)
	}
	defer response.Body.Close()
	body, err := io.ReadAll(io.LimitReader(response.Body, maxResponseBytes+1))
	if err != nil {
		return nil, response.StatusCode, fmt.Errorf("%w: read: %v", ErrUnavailable, err)
	}
	if len(body) > maxResponseBytes {
		return nil, response.StatusCode, fmt.Errorf("%w: response larger than %d bytes", ErrUnavailable, maxResponseBytes)
	}
	return body, response.StatusCode, nil
}

// rewound copies request with a fresh body, or reports false when the body
// cannot be read again.
func rewound(request *http.Request) (*http.Request, bool) {
	again := request.Clone(request.Context())
	if request.Body == nil || request.Body == http.NoBody {
		return again, true
	}
	if request.GetBody == nil {
		return nil, false
	}
	body, err := request.GetBody()
	if err != nil {
		return nil, false
	}
	again.Body = body
	return again, true
}

func (c *Client) postTo(ctx context.Context, target string, form url.Values) (*apiResponse, error) {
	request, err := http.NewRequestWithContext(ctx, http.MethodPost, target, strings.NewReader(form.Encode()))
	if err != nil {
		return nil, fmt.Errorf("%w: %v", ErrUnavailable, err)
	}
	request.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	body, status, err := c.do(request)
	if err != nil {
		return nil, err
	}
	var decoded apiResponse
	if err := json.Unmarshal(body, &decoded); err != nil {
		return nil, fmt.Errorf("%w: status %d, undecodable body", ErrUnavailable, status)
	}
	if status != http.StatusOK || decoded.Status != "success" {
		return nil, fmt.Errorf("%w: status %d %s: %s", ErrUnavailable, status, decoded.ErrorType, decoded.Error)
	}
	return &decoded, nil
}

func parseValue(raw json.RawMessage) (int64, float64, error) {
	var pair [2]json.RawMessage
	if err := json.Unmarshal(raw, &pair); err != nil {
		return 0, 0, err
	}
	var at float64
	if err := json.Unmarshal(pair[0], &at); err != nil {
		return 0, 0, err
	}
	var text string
	if err := json.Unmarshal(pair[1], &text); err != nil {
		return 0, 0, err
	}
	value, err := strconv.ParseFloat(text, 64)
	return int64(at), value, err
}

// Query runs an instant query at the given time.
func (c *Client) Query(ctx context.Context, expr string, at time.Time) ([]Sample, error) {
	expr = rollupsFor(capSelectors(expr, metricSelectorMax), at)
	form := url.Values{"query": {expr}, "time": {strconv.FormatInt(at.Unix(), 10)}}
	decoded, err := c.postTo(ctx, c.promBase(at.Add(-longestSelector(expr)))+"/api/v1/query", form)
	if err != nil {
		return nil, err
	}
	if decoded.Data.ResultType != "vector" {
		return nil, fmt.Errorf("%w: unexpected result type %q", ErrUnavailable, decoded.Data.ResultType)
	}
	return decodeVector(decoded)
}

// QueryRange runs a range query.
func (c *Client) QueryRange(ctx context.Context, expr string, start, end time.Time, step time.Duration) ([]Series, error) {
	expr = rollupsFor(capSelectors(expr, metricSelectorMax), start)
	form := url.Values{
		"query": {expr},
		"start": {strconv.FormatInt(start.Unix(), 10)},
		"end":   {strconv.FormatInt(end.Unix(), 10)},
		"step":  {strconv.FormatInt(int64(step/time.Second), 10)},
	}
	decoded, err := c.postTo(ctx, c.promBase(start.Add(-longestSelector(expr)))+"/api/v1/query_range", form)
	if err != nil {
		return nil, err
	}
	if decoded.Data.ResultType != "matrix" {
		return nil, fmt.Errorf("%w: unexpected result type %q", ErrUnavailable, decoded.Data.ResultType)
	}
	return decodeMatrix(decoded)
}
