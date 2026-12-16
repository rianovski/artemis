package artemis

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"math"
	"net/http"
	"net/url"
	"slices"
	"sort"
	"strings"
	"sync"
	"time"
)

// AzureMonitor reads Azure with a read-only service principal: the catalog a
// workspace checks from (Resource Graph) and, every minute, the metrics of
// what any workspace checked (Azure Monitor metrics:getBatch, 50 resources of
// one type and region a call, a quota of its own apart from Resource
// Manager's ~12k calls an hour per subscription). It writes them to the
// metric store with Prometheus remote write, under the names the hub's
// exporter used.
type AzureMonitor struct {
	tenant, client, secret string
	writeURL, writeToken   string
	http                   *http.Client
	now                    func() time.Time
	// login, management and metricsURL are Azure's addresses (tests swap them).
	login, management string
	metricsURL        func(location, subscription string) string

	mu      sync.Mutex
	tokens  map[string]azureToken
	catalog *AzureCatalog
	// grain5 holds types whose metrics Azure keeps only at five minutes.
	grain5 map[string]bool
	// noBatch holds subscriptions where the principal may not use the batch
	// API (it needs Microsoft.Authorization/checkAccess/read there): their
	// resources are read one call each, until the time kept.
	noBatch map[string]time.Time
}

type azureToken struct {
	value   string
	expires time.Time
}

// AzureMonitorConfig is where AzureMonitor reads and writes.
type AzureMonitorConfig struct {
	TenantID, ClientID, ClientSecret string
	// WriteURL is the metric store's remote-write address; "" reads only
	// (the catalog), as on an install outside the hub's cluster.
	WriteURL, WriteToken string
}

// NewAzureMonitor is nil without a service principal.
func NewAzureMonitor(cfg AzureMonitorConfig) *AzureMonitor {
	if strings.TrimSpace(cfg.TenantID) == "" || strings.TrimSpace(cfg.ClientID) == "" || strings.TrimSpace(cfg.ClientSecret) == "" {
		return nil
	}
	return &AzureMonitor{
		tenant: strings.TrimSpace(cfg.TenantID), client: strings.TrimSpace(cfg.ClientID), secret: strings.TrimSpace(cfg.ClientSecret),
		writeURL: strings.TrimSpace(cfg.WriteURL), writeToken: strings.TrimSpace(cfg.WriteToken),
		http: &http.Client{Timeout: 45 * time.Second}, now: time.Now,
		login: "https://login.microsoftonline.com", management: azureManagement,
		metricsURL: func(location, subscription string) string {
			return "https://" + url.PathEscape(location) + ".metrics.monitor.azure.com/subscriptions/" + url.PathEscape(subscription)
		},
		tokens: map[string]azureToken{}, grain5: map[string]bool{}, noBatch: map[string]time.Time{},
	}
}

// Writes reports whether the collector has somewhere to write.
func (m *AzureMonitor) Writes() bool { return m != nil && m.writeURL != "" }

const (
	azureManagement = "https://management.azure.com"
	azureMetrics    = "https://metrics.monitor.azure.com"
)

func (m *AzureMonitor) token(ctx context.Context, resource string) (string, error) {
	m.mu.Lock()
	if t, ok := m.tokens[resource]; ok && m.now().Before(t.expires) {
		m.mu.Unlock()
		return t.value, nil
	}
	m.mu.Unlock()
	form := url.Values{"client_id": {m.client}, "client_secret": {m.secret}, "scope": {resource + "/.default"}, "grant_type": {"client_credentials"}}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, m.login+"/"+url.PathEscape(m.tenant)+"/oauth2/v2.0/token", strings.NewReader(form.Encode()))
	if err != nil {
		return "", err
	}
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	var body struct {
		AccessToken string `json:"access_token"`
		ExpiresIn   int    `json:"expires_in"`
	}
	if err := m.do(req, &body); err != nil {
		return "", fmt.Errorf("azure token: %w", err)
	}
	m.mu.Lock()
	m.tokens[resource] = azureToken{value: body.AccessToken, expires: m.now().Add(time.Duration(max(body.ExpiresIn-300, 60)) * time.Second)}
	m.mu.Unlock()
	return body.AccessToken, nil
}

// azureHTTPError is an answer Azure refused, with its message.
type azureHTTPError struct {
	status  int
	message string
}

func (e *azureHTTPError) Error() string { return fmt.Sprintf("HTTP %d: %s", e.status, e.message) }

func (m *AzureMonitor) do(req *http.Request, out any) error {
	resp, err := m.http.Do(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	data, err := io.ReadAll(io.LimitReader(resp.Body, 64<<20))
	if err != nil {
		return err
	}
	if resp.StatusCode/100 != 2 {
		message := strings.TrimSpace(string(data))
		var e struct {
			Error struct {
				Message string `json:"message"`
			} `json:"error"`
			Message string `json:"message"`
		}
		if json.Unmarshal(data, &e) == nil {
			if e.Error.Message != "" {
				message = e.Error.Message
			} else if e.Message != "" {
				message = e.Message
			}
		}
		if len(message) > 300 {
			message = message[:300]
		}
		return &azureHTTPError{status: resp.StatusCode, message: message}
	}
	if out == nil {
		return nil
	}
	return json.Unmarshal(data, out)
}

// azureCatalogFresh is how long the catalog is kept before Resource Graph is
// asked again.
const azureCatalogFresh = 10 * time.Minute

// Catalog lists every resource of a type Artemis reads, across every
// subscription the principal sees.
func (m *AzureMonitor) Catalog(ctx context.Context, refresh bool) (*AzureCatalog, error) {
	m.mu.Lock()
	cached := m.catalog
	m.mu.Unlock()
	if cached != nil && !refresh && m.now().Sub(cached.GeneratedAt) < azureCatalogFresh {
		return cached, nil
	}
	token, err := m.token(ctx, azureManagement)
	if err != nil {
		return nil, err
	}
	types := make([]string, 0, len(azureKinds))
	for _, k := range azureKinds {
		types = append(types, `"`+strings.ToLower(k.resourceType)+`"`)
	}
	query := `resources
| where type in~ (` + strings.Join(types, ",") + `)
| where not(type =~ "microsoft.sql/servers/databases" and name endswith "/master")
| extend state = coalesce(tostring(properties.state), tostring(properties.extended.instanceView.powerState.displayStatus), "")
| join kind=leftouter (resourcecontainers | where type =~ "microsoft.resources/subscriptions" | project subscriptionId, subscriptionName = name) on subscriptionId
| project id = tolower(id), name, type = tolower(type), location = tolower(location), resourceGroup, subscriptionId, subscriptionName, state
| order by id asc`
	out := &AzureCatalog{GeneratedAt: m.now().UTC(), Kinds: AzureKindLabels(), Resources: []AzureCatalogItem{}}
	skip := ""
	for page := 0; page < 50; page++ {
		payload := map[string]any{"query": query, "options": map[string]any{"$top": 1000, "resultFormat": "objectArray"}}
		if skip != "" {
			payload["options"].(map[string]any)["$skipToken"] = skip
		}
		data, _ := json.Marshal(payload)
		req, err := http.NewRequestWithContext(ctx, http.MethodPost, m.management+"/providers/Microsoft.ResourceGraph/resources?api-version=2022-10-01", bytes.NewReader(data))
		if err != nil {
			return nil, err
		}
		req.Header.Set("Authorization", "Bearer "+token)
		req.Header.Set("Content-Type", "application/json")
		var body struct {
			Data []struct {
				ID               string `json:"id"`
				Name             string `json:"name"`
				Type             string `json:"type"`
				Location         string `json:"location"`
				ResourceGroup    string `json:"resourceGroup"`
				SubscriptionID   string `json:"subscriptionId"`
				SubscriptionName string `json:"subscriptionName"`
				State            string `json:"state"`
			} `json:"data"`
			SkipToken string `json:"$skipToken"`
		}
		if err := m.do(req, &body); err != nil {
			return nil, fmt.Errorf("azure resource graph: %w", err)
		}
		for _, row := range body.Data {
			k := azureKindOf(row.Type)
			if k == nil {
				continue
			}
			out.Resources = append(out.Resources, AzureCatalogItem{ID: row.ID, Kind: k.key, Type: row.Type, Name: row.Name,
				ResourceGroup: row.ResourceGroup, SubscriptionID: row.SubscriptionID, SubscriptionName: row.SubscriptionName,
				Location: row.Location, State: row.State})
		}
		if body.SkipToken == "" {
			break
		}
		skip = body.SkipToken
	}
	m.mu.Lock()
	m.catalog = out
	m.mu.Unlock()
	return out, nil
}

// AzureSelectionReader is where the collector learns what to read.
type AzureSelectionReader interface {
	AzureSelection(ctx context.Context, workspaceID, projectID int64) ([]AzureCatalogItem, error)
}

// azureCollectEvery is the collector's beat; Azure keeps most metrics at one
// minute and publishes them about two minutes late.
const azureCollectEvery = time.Minute

// azureBatchSize is the most resources metrics:getBatch takes in one call.
const azureBatchSize = 50

// RunCollector reads and writes every minute until ctx ends.
func (m *AzureMonitor) RunCollector(ctx context.Context, store AzureSelectionReader) {
	if !m.Writes() {
		return
	}
	for {
		start := m.now()
		if n, err := m.CollectOnce(ctx, store); err != nil {
			slog.WarnContext(ctx, "azure collector", slog.String("cause", err.Error()), slog.Int("series", n))
		}
		select {
		case <-ctx.Done():
			return
		case <-time.After(time.Until(start.Add(azureCollectEvery))):
		}
	}
}

// azureWriteSample is one value read for one series.
type azureWriteSample struct {
	labels []azureLabel
	value  float64
}

type azureLabel struct{ name, value string }

// CollectOnce reads every checked resource once and writes what it read; it
// answers how many series it wrote. A failed batch is reported but the
// others are still written.
func (m *AzureMonitor) CollectOnce(ctx context.Context, store AzureSelectionReader) (int, error) {
	selected, err := store.AzureSelection(ctx, 0, AzureAnyProject)
	if err != nil {
		return 0, err
	}
	if len(selected) == 0 {
		return 0, nil
	}
	type group struct{ subscription, location, kind string }
	groups := map[group][]AzureCatalogItem{}
	for _, item := range selected {
		k := azureKindOf(item.Type)
		if k == nil || item.Location == "" || item.SubscriptionID == "" {
			continue
		}
		g := group{item.SubscriptionID, item.Location, k.key}
		groups[g] = append(groups[g], item)
	}
	token, err := m.token(ctx, azureMetrics)
	if err != nil {
		return 0, err
	}
	at := m.now()
	var (
		mu      sync.Mutex
		samples []azureWriteSample
		errs    []error
		wg      sync.WaitGroup
		limit   = make(chan struct{}, 8)
	)
	for g, items := range groups {
		kind := azureKindOf(items[0].Type)
		for start := 0; start < len(items); start += azureBatchSize {
			chunk := items[start:min(start+azureBatchSize, len(items))]
			wg.Add(1)
			go func(subscription, location string, chunk []AzureCatalogItem) {
				defer wg.Done()
				limit <- struct{}{}
				defer func() { <-limit }()
				got, err := m.readBatch(ctx, token, subscription, location, kind, chunk, at)
				mu.Lock()
				defer mu.Unlock()
				if err != nil {
					errs = append(errs, fmt.Errorf("%s %s %s: %w", kind.key, location, subscription, err))
				}
				samples = append(samples, got...)
			}(g.subscription, g.location, chunk)
		}
	}
	wg.Wait()
	if len(samples) > 0 {
		if err := m.write(ctx, samples, at); err != nil {
			errs = append(errs, err)
			return 0, errors.Join(errs...)
		}
	}
	return len(samples), errors.Join(errs...)
}

// azureNamesPerCall is how many metric names Azure Monitor takes in one call.
const azureNamesPerCall = 20

// readBatch reads one batch of resources, each column's latest complete
// value. A kind with more than azureNamesPerCall metrics takes one call per
// group of names.
func (m *AzureMonitor) readBatch(ctx context.Context, token, subscription, location string, kind *azureKind, items []AzureCatalogItem, at time.Time) ([]azureWriteSample, error) {
	names := []string{}
	aggsOf := map[string][]string{}
	for _, c := range kind.columns {
		if _, ok := aggsOf[c.azure]; !ok {
			names = append(names, c.azure)
		}
		a := strings.ToLower(c.agg)
		if !slices.Contains(aggsOf[c.azure], a) {
			aggsOf[c.azure] = append(aggsOf[c.azure], a)
		}
	}
	ids := make([]string, 0, len(items))
	for _, item := range items {
		ids = append(ids, item.ID)
	}
	body := &azureBatchAnswer{}
	var failed []error
	for start := 0; start < len(names); start += azureNamesPerCall {
		part := names[start:min(start+azureNamesPerCall, len(names))]
		aggs := []string{}
		for _, name := range part {
			for _, a := range aggsOf[name] {
				if !slices.Contains(aggs, a) {
					aggs = append(aggs, a)
				}
			}
		}
		got, err := m.readNames(ctx, token, subscription, location, kind, part, aggs, ids, at)
		if err != nil {
			// The other groups of names are still written.
			failed = append(failed, err)
			continue
		}
		body.Values = append(body.Values, got.Values...)
	}
	byID := map[string]AzureCatalogItem{}
	for _, item := range items {
		byID[item.ID] = item
	}
	out := []azureWriteSample{}
	for _, resource := range body.Values {
		item, ok := byID[strings.ToLower(resource.ResourceID)]
		if !ok {
			continue
		}
		labels := azureSeriesLabels(item)
		for _, metric := range resource.Value {
			for _, c := range kind.columns {
				if !strings.EqualFold(c.azure, metric.Name.Value) {
					continue
				}
				value, ok := latestAzureValue(metric.Timeseries, c.agg)
				if !ok {
					continue
				}
				out = append(out, azureWriteSample{labels: append([]azureLabel{{"__name__", kind.prefix + c.metric}}, labels...), value: value})
			}
		}
	}
	return out, errors.Join(failed...)
}

// readNames is one getBatch read (or, where a subscription refuses the
// batch API, one call per resource) of some of a kind's metrics.
func (m *AzureMonitor) readNames(ctx context.Context, token, subscription, location string, kind *azureKind, names, aggs, ids []string, at time.Time) (*azureBatchAnswer, error) {
	m.mu.Lock()
	grain := "PT1M"
	if m.grain5[kind.key] {
		grain = "PT5M"
	}
	single := m.now().Before(m.noBatch[subscription])
	m.mu.Unlock()
	read := m.getBatch
	if single {
		read = m.getEach
	}
	body, err := read(ctx, token, subscription, location, kind.resourceType, names, aggs, ids, grain, at)
	var denied *azureHTTPError
	if err != nil && !single && errors.As(err, &denied) && denied.status == http.StatusForbidden {
		m.mu.Lock()
		m.noBatch[subscription] = m.now().Add(azureNoBatchKeep)
		m.mu.Unlock()
		slog.WarnContext(ctx, "azure collector: batch API refused, reading one resource a call", slog.String("subscription", subscription))
		read = m.getEach
		body, err = read(ctx, token, subscription, location, kind.resourceType, names, aggs, ids, grain, at)
	}
	var refused *azureHTTPError
	if err != nil && grain == "PT1M" && errors.As(err, &refused) && refused.status == http.StatusBadRequest && strings.Contains(strings.ToLower(refused.message), "time grain") {
		m.mu.Lock()
		m.grain5[kind.key] = true
		m.mu.Unlock()
		body, err = read(ctx, token, subscription, location, kind.resourceType, names, aggs, ids, "PT5M", at)
	}
	return body, err
}

// azureNoBatchKeep is how long a subscription that refused the batch API is
// read one resource a call before the batch API is tried again.
const azureNoBatchKeep = time.Hour

// getEach reads ids one Resource Manager call each, as getBatch answers.
// Calls run four at a time; a resource that fails is left out and the first
// failure is reported once every resource was tried.
func (m *AzureMonitor) getEach(ctx context.Context, _ string, _, _, _ string, names, aggs, ids []string, grain string, at time.Time) (*azureBatchAnswer, error) {
	token, err := m.token(ctx, azureManagement)
	if err != nil {
		return nil, err
	}
	q := url.Values{
		"api-version": {"2023-10-01"},
		"metricnames": {strings.Join(names, ",")},
		"aggregation": {strings.Join(aggs, ",")},
		"interval":    {grain},
		"timespan":    {at.Add(-12*time.Minute).UTC().Format(time.RFC3339) + "/" + at.UTC().Format(time.RFC3339)},
	}
	out := &azureBatchAnswer{}
	var (
		mu    sync.Mutex
		first error
		wg    sync.WaitGroup
		limit = make(chan struct{}, 4)
	)
	for _, id := range ids {
		wg.Add(1)
		go func(id string) {
			defer wg.Done()
			limit <- struct{}{}
			defer func() { <-limit }()
			req, err := http.NewRequestWithContext(ctx, http.MethodGet, m.management+id+"/providers/microsoft.insights/metrics?"+q.Encode(), nil)
			if err == nil {
				req.Header.Set("Authorization", "Bearer "+token)
				var one azureResourceAnswer
				if err = m.do(req, &one); err == nil {
					mu.Lock()
					out.Values = append(out.Values, azureResourceValues{ResourceID: id, Value: one.Value})
					mu.Unlock()
					return
				}
			}
			mu.Lock()
			if first == nil {
				first = err
			}
			mu.Unlock()
		}(id)
	}
	wg.Wait()
	if len(out.Values) == 0 && first != nil {
		return nil, first
	}
	return out, nil
}

type azureMetricValue struct {
	Name struct {
		Value string `json:"value"`
	} `json:"name"`
	Timeseries []struct {
		Data []map[string]any `json:"data"`
	} `json:"timeseries"`
}

type azureResourceValues struct {
	ResourceID string             `json:"resourceid"`
	Value      []azureMetricValue `json:"value"`
}

type azureResourceAnswer struct {
	Value []azureMetricValue `json:"value"`
}

type azureBatchAnswer struct {
	Values []azureResourceValues `json:"values"`
}

func (m *AzureMonitor) getBatch(ctx context.Context, token, subscription, location, resourceType string, names, aggs, ids []string, grain string, at time.Time) (*azureBatchAnswer, error) {
	q := url.Values{
		"api-version":     {"2024-02-01"},
		"metricnamespace": {strings.ToLower(resourceType)},
		"metricnames":     {strings.Join(names, ",")},
		"aggregation":     {strings.Join(aggs, ",")},
		"interval":        {grain},
		"starttime":       {at.Add(-12 * time.Minute).UTC().Format(time.RFC3339)},
		"endtime":         {at.UTC().Format(time.RFC3339)},
	}
	data, _ := json.Marshal(map[string]any{"resourceids": ids})
	endpoint := m.metricsURL(location, subscription) + "/metrics:getBatch?" + q.Encode()
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, endpoint, bytes.NewReader(data))
	if err != nil {
		return nil, err
	}
	req.Header.Set("Authorization", "Bearer "+token)
	req.Header.Set("Content-Type", "application/json")
	var body azureBatchAnswer
	if err := m.do(req, &body); err != nil {
		return nil, err
	}
	return &body, nil
}

// latestAzureValue is the newest point that has agg. Azure answers the
// current minute with a point that is still filling, so the newest point is
// taken only when an older one also has a value and it is not the last
// minute: otherwise the one before it.
func latestAzureValue(series []struct {
	Data []map[string]any `json:"data"`
}, agg string) (float64, bool) {
	if len(series) == 0 {
		return 0, false
	}
	key := strings.ToLower(agg)
	values := []float64{}
	for _, point := range series[0].Data {
		v, ok := point[key].(float64)
		if !ok || math.IsNaN(v) {
			continue
		}
		values = append(values, v)
	}
	switch len(values) {
	case 0:
		return 0, false
	case 1:
		return values[0], true
	}
	// The last point Azure has is usually the minute still filling.
	return values[len(values)-2], true
}

// azureSeriesLabels are the labels the hub's exporter gave a resource.
func azureSeriesLabels(item AzureCatalogItem) []azureLabel {
	parts := strings.Split(item.ID, "/")
	name := item.Name
	if len(parts) >= 9 {
		name = parts[8]
	}
	return []azureLabel{
		{"job", "artemis-azure"},
		{"resourceGroup", item.ResourceGroup},
		{"resourceID", item.ID},
		{"resourceName", name},
		{"resourceType", strings.ToLower(item.Type)},
		{"subscriptionID", item.SubscriptionID},
		{"subscriptionName", item.SubscriptionName},
	}
}

// write sends samples with Prometheus remote write 1.0 (protobuf, snappy).
func (m *AzureMonitor) write(ctx context.Context, samples []azureWriteSample, at time.Time) error {
	payload := snappyEncode(encodeWriteRequest(samples, at.UnixMilli()))
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, m.writeURL, bytes.NewReader(payload))
	if err != nil {
		return err
	}
	req.Header.Set("Content-Type", "application/x-protobuf")
	req.Header.Set("Content-Encoding", "snappy")
	req.Header.Set("X-Prometheus-Remote-Write-Version", "0.1.0")
	req.Header.Set("User-Agent", "console-azure-collector")
	if m.writeToken != "" {
		req.Header.Set("Authorization", "Bearer "+m.writeToken)
	}
	resp, err := m.http.Do(req)
	if err != nil {
		return fmt.Errorf("remote write: %w", err)
	}
	defer resp.Body.Close()
	if resp.StatusCode/100 != 2 {
		message, _ := io.ReadAll(io.LimitReader(resp.Body, 512))
		return fmt.Errorf("remote write: HTTP %d: %s", resp.StatusCode, strings.TrimSpace(string(message)))
	}
	return nil
}

// encodeWriteRequest is a prometheus.WriteRequest: timeseries (1) of labels
// (1: name 1, value 2) sorted by name and one sample (2: value 1, timestamp 2).
func encodeWriteRequest(samples []azureWriteSample, timestampMs int64) []byte {
	var out []byte
	for _, s := range samples {
		labels := append([]azureLabel(nil), s.labels...)
		sort.Slice(labels, func(i, j int) bool { return labels[i].name < labels[j].name })
		var ts []byte
		for _, l := range labels {
			if l.value == "" {
				continue
			}
			var lb []byte
			lb = appendBytesField(lb, 1, []byte(l.name))
			lb = appendBytesField(lb, 2, []byte(l.value))
			ts = appendBytesField(ts, 1, lb)
		}
		var sample []byte
		sample = append(sample, 0x09) // field 1, fixed64
		sample = binary.LittleEndian.AppendUint64(sample, math.Float64bits(s.value))
		sample = append(sample, 0x10) // field 2, varint
		sample = binary.AppendUvarint(sample, uint64(timestampMs))
		ts = appendBytesField(ts, 2, sample)
		out = appendBytesField(out, 1, ts)
	}
	return out
}

func appendBytesField(b []byte, field int, value []byte) []byte {
	b = binary.AppendUvarint(b, uint64(field<<3|2))
	b = binary.AppendUvarint(b, uint64(len(value)))
	return append(b, value...)
}

// snappyEncode writes data as a valid snappy block of literals only: no
// compression, which the store accepts, and no dependency for it.
func snappyEncode(data []byte) []byte {
	out := binary.AppendUvarint(nil, uint64(len(data)))
	const chunk = 1 << 16
	for len(data) > 0 {
		n := min(len(data), chunk)
		switch {
		case n <= 60:
			out = append(out, byte(n-1)<<2)
		case n <= 1<<8:
			out = append(out, 60<<2, byte(n-1))
		default:
			out = append(out, 61<<2, byte(n-1), byte((n-1)>>8))
		}
		out = append(out, data[:n]...)
		data = data[n:]
	}
	return out
}
