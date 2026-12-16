package artemis

import (
	"context"
	"encoding/binary"
	"encoding/json"
	"io"
	"math"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"
)

// Every column keeps the series name the hub's exporter gave it:
// {metric}_{aggregation}_{unit}, the Azure name in lower snake case.
func TestAzureColumnsKeepExporterNames(t *testing.T) {
	for _, k := range azureKinds {
		if !strings.HasPrefix(k.prefix, "azure_"+strings.NewReplacer(".", "_", "/", "_").Replace(strings.ToLower(k.resourceType))+"_") {
			t.Errorf("%s: prefix %q does not match type %q", k.key, k.prefix, k.resourceType)
		}
		for _, c := range k.columns {
			want := strings.ReplaceAll(strings.ToLower(c.azure), " ", "_") + "_" + strings.ToLower(c.agg) + "_"
			if !strings.HasPrefix(c.metric, want) {
				t.Errorf("%s/%s: metric %q, want prefix %q", k.key, c.Key, c.metric, want)
			}
		}
	}
}

func TestLatestAzureValueSkipsTheMinuteStillFilling(t *testing.T) {
	series := []struct {
		Data []map[string]any `json:"data"`
	}{{Data: []map[string]any{{"total": 10.0}, {}, {"total": 30.0}, {"total": 4.0}}}}
	if v, ok := latestAzureValue(series, "Total"); !ok || v != 30 {
		t.Fatalf("got %v %v, want 30", v, ok)
	}
	one := series
	one[0].Data = []map[string]any{{"average": 2.5}}
	if v, ok := latestAzureValue(one, "Average"); !ok || v != 2.5 {
		t.Fatalf("one point: got %v %v", v, ok)
	}
	if _, ok := latestAzureValue(nil, "Total"); ok {
		t.Fatal("no series must read nothing")
	}
}

func TestResolveAzureSelectionRefusesUnknownIDs(t *testing.T) {
	catalog := &AzureCatalog{Resources: []AzureCatalogItem{{ID: "/subscriptions/a/resourcegroups/rg/providers/microsoft.web/sites/b"}, {ID: "/subscriptions/a/resourcegroups/rg/providers/microsoft.web/sites/a"}}}
	got, err := ResolveAzureSelection(catalog, []string{" /SUBSCRIPTIONS/a/resourcegroups/rg/providers/microsoft.web/sites/b", "/subscriptions/a/resourcegroups/rg/providers/microsoft.web/sites/a", "/subscriptions/a/resourcegroups/rg/providers/microsoft.web/sites/a"})
	if err != nil || len(got) != 2 || !strings.HasSuffix(got[0].ID, "/a") {
		t.Fatalf("got %+v %v", got, err)
	}
	if _, err := ResolveAzureSelection(catalog, []string{"/subscriptions/x"}); err != ErrAzureUnknownResource {
		t.Fatalf("unknown id: %v", err)
	}
}

func TestAzureForListsOnlyCheckedResourcesAndWaitingOnes(t *testing.T) {
	v := 1.0
	all := &Azure{Resources: []AzureResource{
		{ID: "vm-a", Kind: "vm", Name: "a", Subscription: "S1", Values: map[string]*float64{"cpu": &v}},
		{ID: "vm-b", Kind: "vm", Name: "b", Subscription: "S2", Values: map[string]*float64{"cpu": &v}},
	}}
	got := AzureFor(all, []AzureCatalogItem{{ID: "vm-b", Kind: "vm"}, {ID: "app-1", Kind: "appservice", Name: "orders", SubscriptionName: "S3"}})
	// Kinds keep the page's order: virtual machines first.
	if len(got.Resources) != 2 || got.Resources[0].ID != "vm-b" || got.Resources[1].ID != "app-1" {
		t.Fatalf("resources %+v", got.Resources)
	}
	if len(got.Resources[1].Values) != 0 || len(got.Kinds) != 2 || got.Kinds[0].Key != "vm" || got.Kinds[1].Key != "appservice" {
		t.Fatalf("kinds %+v", got.Kinds)
	}
	if strings.Join(got.Subscriptions, ",") != "S2,S3" {
		t.Fatalf("subscriptions %v", got.Subscriptions)
	}
}

// snappyDecode reads the literal-only blocks snappyEncode writes.
func snappyDecode(t *testing.T, b []byte) []byte {
	t.Helper()
	size, n := binary.Uvarint(b)
	b = b[n:]
	var out []byte
	for len(b) > 0 {
		tag := b[0]
		if tag&3 != 0 {
			t.Fatalf("not a literal: %x", tag)
		}
		length := int(tag>>2) + 1
		b = b[1:]
		switch tag >> 2 {
		case 60:
			length = int(b[0]) + 1
			b = b[1:]
		case 61:
			length = int(b[0]) | int(b[1])<<8 + 1
			b = b[2:]
		}
		out = append(out, b[:length]...)
		b = b[length:]
	}
	if uint64(len(out)) != size {
		t.Fatalf("decoded %d bytes, header says %d", len(out), size)
	}
	return out
}

func TestSnappyLiteralBlocksRoundTrip(t *testing.T) {
	for _, n := range []int{0, 1, 60, 61, 256, 257, 70000, 200000} {
		in := make([]byte, n)
		for i := range in {
			in[i] = byte(i * 7)
		}
		if got := snappyDecode(t, snappyEncode(in)); string(got) != string(in) {
			t.Fatalf("n=%d: round trip differs", n)
		}
	}
}

// readField reads one protobuf field (wire type 2 or fixed64/varint).
func readFields(t *testing.T, b []byte) map[int][][]byte {
	t.Helper()
	out := map[int][][]byte{}
	for len(b) > 0 {
		key, n := binary.Uvarint(b)
		b = b[n:]
		field, wire := int(key>>3), key&7
		switch wire {
		case 2:
			l, n := binary.Uvarint(b)
			b = b[n:]
			out[field] = append(out[field], b[:l])
			b = b[l:]
		case 1:
			out[field] = append(out[field], b[:8])
			b = b[8:]
		case 0:
			_, n := binary.Uvarint(b)
			out[field] = append(out[field], b[:n])
			b = b[n:]
		default:
			t.Fatalf("wire type %d", wire)
		}
	}
	return out
}

func TestCollectOnceReadsCheckedResourcesInBatchesAndWritesThem(t *testing.T) {
	var mu sync.Mutex
	batches := map[string]int{}
	var written []byte
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case strings.HasSuffix(r.URL.Path, "/oauth2/v2.0/token"):
			_ = r.ParseForm()
			_ = json.NewEncoder(w).Encode(map[string]any{"access_token": "t-" + r.Form.Get("scope"), "expires_in": 3600})
		case strings.HasSuffix(r.URL.Path, "/metrics:getBatch"):
			if r.Header.Get("Authorization") != "Bearer t-https://metrics.monitor.azure.com/.default" {
				t.Errorf("batch token %q", r.Header.Get("Authorization"))
			}
			var body struct {
				ResourceIDs []string `json:"resourceids"`
			}
			_ = json.NewDecoder(r.Body).Decode(&body)
			mu.Lock()
			batches[r.URL.Path+"|"+r.URL.Query().Get("metricnamespace")] += 1
			if len(body.ResourceIDs) > azureBatchSize {
				t.Errorf("batch of %d", len(body.ResourceIDs))
			}
			names := strings.Split(r.URL.Query().Get("metricnames"), ",")
			if len(names) > azureNamesPerCall {
				t.Errorf("%d metric names in one call", len(names))
			}
			mu.Unlock()
			values := []map[string]any{}
			for _, id := range body.ResourceIDs {
				metrics := []map[string]any{}
				if slices.Contains(names, "Requests") {
					metrics = append(metrics, map[string]any{"name": map[string]any{"value": "Requests"}, "timeseries": []map[string]any{{"data": []map[string]any{{"total": 120.0}, {"total": 3.0}}}}})
				}
				if slices.Contains(names, "HttpResponseTime") {
					metrics = append(metrics, map[string]any{"name": map[string]any{"value": "HttpResponseTime"}, "timeseries": []map[string]any{{"data": []map[string]any{{"average": 0.25}, {"average": 9.0}}}}})
				}
				values = append(values, map[string]any{"resourceid": strings.ToUpper(id), "value": metrics})
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"values": values})
		case r.URL.Path == "/write":
			if r.Header.Get("Content-Encoding") != "snappy" || r.Header.Get("Authorization") != "Bearer w" {
				t.Errorf("write headers %v", r.Header)
			}
			b, _ := io.ReadAll(r.Body)
			mu.Lock()
			written = b
			mu.Unlock()
		default:
			t.Errorf("unexpected %s", r.URL.Path)
			http.NotFound(w, r)
		}
	}))
	defer server.Close()
	m := NewAzureMonitor(AzureMonitorConfig{TenantID: "tn", ClientID: "c", ClientSecret: "s", WriteURL: server.URL + "/write", WriteToken: "w"})
	m.login, m.management = server.URL, server.URL
	m.metricsURL = func(location, subscription string) string { return server.URL + "/" + location + "/" + subscription }
	m.now = func() time.Time { return time.Date(2026, 12, 16, 3, 0, 0, 0, time.UTC) }
	items := []AzureCatalogItem{}
	for i := 0; i < 120; i++ {
		items = append(items, AzureCatalogItem{ID: "/subscriptions/s1/resourcegroups/rg/providers/microsoft.web/sites/app" + string(rune('a'+i%26)) + strings.Repeat("x", i/26),
			Type: "microsoft.web/sites", Name: "app", ResourceGroup: "rg", SubscriptionID: "s1", SubscriptionName: "Sub One", Location: "southeastasia"})
	}
	items = append(items, AzureCatalogItem{ID: "/subscriptions/s1/resourcegroups/rg/providers/microsoft.web/sites/far", Type: "microsoft.web/sites", Name: "far", SubscriptionID: "s1", Location: "indonesiacentral"})
	n, err := m.CollectOnce(context.Background(), fakeSelection(items))
	if err != nil {
		t.Fatal(err)
	}
	if n != 2*len(items) {
		t.Fatalf("wrote %d series, want %d", n, 2*len(items))
	}
	// App Services have more than azureNamesPerCall metrics: two calls a batch.
	if batches["/southeastasia/s1/metrics:getBatch|microsoft.web/sites"] != 6 || batches["/indonesiacentral/s1/metrics:getBatch|microsoft.web/sites"] != 2 {
		t.Fatalf("batches %v", batches)
	}
	series := readFields(t, snappyDecode(t, written))[1]
	if len(series) != n {
		t.Fatalf("payload has %d series", len(series))
	}
	found := false
	for _, ts := range series {
		fields := readFields(t, ts)
		labels := map[string]string{}
		for _, l := range fields[1] {
			lf := readFields(t, l)
			labels[string(lf[1][0])] = string(lf[2][0])
		}
		if labels["__name__"] == "azure_microsoft_web_sites_requests_total_count" && labels["resourceName"] == "far" {
			sample := readFields(t, fields[2][0])
			if v := math.Float64frombits(binary.LittleEndian.Uint64(sample[1][0])); v != 120 {
				t.Fatalf("value %v, want the minute before the last (120)", v)
			}
			if labels["subscriptionName"] != "" || labels["job"] != "artemis-azure" {
				t.Fatalf("labels %v", labels)
			}
			found = true
		}
	}
	if !found {
		t.Fatal("far's requests not written")
	}
}

func TestCollectOnceFallsBackToFiveMinutesWhenAzureRefusesOneMinute(t *testing.T) {
	var grains []string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case strings.HasSuffix(r.URL.Path, "/token"):
			_ = json.NewEncoder(w).Encode(map[string]any{"access_token": "t", "expires_in": 3600})
		case strings.HasSuffix(r.URL.Path, "/metrics:getBatch"):
			grain := r.URL.Query().Get("interval")
			grains = append(grains, grain)
			if grain == "PT1M" {
				w.WriteHeader(http.StatusBadRequest)
				_, _ = w.Write([]byte(`{"code":"BadRequest","message":"Commonly allowed time grains: 00:05:00 can not support requested time grain: 00:01:00"}`))
				return
			}
			_, _ = w.Write([]byte(`{"values":[]}`))
		default:
			w.WriteHeader(http.StatusNoContent)
		}
	}))
	defer server.Close()
	m := NewAzureMonitor(AzureMonitorConfig{TenantID: "tn", ClientID: "c", ClientSecret: "s", WriteURL: server.URL + "/write"})
	m.login = server.URL
	m.metricsURL = func(location, subscription string) string { return server.URL }
	sel := fakeSelection{{ID: "/subscriptions/s/resourcegroups/r/providers/microsoft.keyvault/vaults/v", Type: "microsoft.keyvault/vaults", SubscriptionID: "s", Location: "x"}}
	for i := 0; i < 2; i++ {
		if _, err := m.CollectOnce(context.Background(), sel); err != nil {
			t.Fatal(err)
		}
	}
	if strings.Join(grains, ",") != "PT1M,PT5M,PT5M" {
		t.Fatalf("grains %v", grains)
	}
}

type fakeSelection []AzureCatalogItem

var _ AzureSelectionReader = fakeSelection(nil)

func (f fakeSelection) AzureSelection(context.Context, int64, int64) ([]AzureCatalogItem, error) {
	return f, nil
}

// One group of a kind's metric names failing keeps the other group's values.
func TestCollectOnceKeepsTheNamesThatWereRead(t *testing.T) {
	var written []byte
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case strings.HasSuffix(r.URL.Path, "/token"):
			_ = json.NewEncoder(w).Encode(map[string]any{"access_token": "t", "expires_in": 3600})
		case strings.HasSuffix(r.URL.Path, "/metrics:getBatch"):
			names := strings.Split(r.URL.Query().Get("metricnames"), ",")
			if !slices.Contains(names, "Requests") {
				http.Error(w, "busy", http.StatusServiceUnavailable)
				return
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"values": []map[string]any{{"resourceid": "/subscriptions/s1/resourcegroups/rg/providers/microsoft.web/sites/app",
				"value": []map[string]any{{"name": map[string]any{"value": "Requests"}, "timeseries": []map[string]any{{"data": []map[string]any{{"total": 6.0}, {"total": 1.0}}}}}}}}})
		case r.URL.Path == "/write":
			written, _ = io.ReadAll(r.Body)
		}
	}))
	defer server.Close()
	m := NewAzureMonitor(AzureMonitorConfig{TenantID: "tn", ClientID: "c", ClientSecret: "s", WriteURL: server.URL + "/write"})
	m.login, m.management = server.URL, server.URL
	m.metricsURL = func(location, subscription string) string { return server.URL + "/" + location + "/" + subscription }
	m.now = func() time.Time { return time.Date(2026, 12, 16, 3, 0, 0, 0, time.UTC) }
	items := []AzureCatalogItem{{ID: "/subscriptions/s1/resourcegroups/rg/providers/microsoft.web/sites/app", Type: "microsoft.web/sites", Name: "app", SubscriptionID: "s1", Location: "southeastasia"}}
	n, err := m.CollectOnce(context.Background(), fakeSelection(items))
	if err == nil || n != 1 || len(written) == 0 {
		t.Fatalf("n %d err %v written %d", n, err, len(written))
	}
}
