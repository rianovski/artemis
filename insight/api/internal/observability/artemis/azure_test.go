package artemis

import (
	"context"
	"errors"
	"net/http"
	"os"
	"strings"
	"testing"
	"time"
)

const vmID = "/subscriptions/00000000-0000-0000-0000-000000000002/resourcegroups/rg-one/providers/microsoft.compute/virtualmachines/vm-01"

func azureSample(id, name string, v float64) Sample {
	return Sample{Labels: map[string]string{"resourceID": id, "resourceName": name, "resourceGroup": "rg-one", "subscriptionName": "HSO-STAR-DEV"}, Value: v}
}

func TestAzureListsResourcesPerKindWithRates(t *testing.T) {
	f := &fakeQuerier{instant: []rule{
		{contains: "virtualmachines_percentage_cpu", samples: []Sample{azureSample(vmID, "vm-01", 42), azureSample(vmID+"b", "Alpha", 3)}},
		{contains: "virtualmachines_network_in_total", samples: []Sample{azureSample(vmID, "vm-01", 6000)}},
		{contains: "redis_serverload", samples: []Sample{azureSample("/r", "cache", 10)}},
	}}
	got, err := NewService(f).Azure(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	for _, expr := range f.asked {
		if !strings.HasPrefix(expr, "max by (resourceID, resourceName, resourceGroup, subscriptionName) (last_over_time(azure_microsoft_") &&
			!strings.HasPrefix(expr, "max by (resourceID, resourceName, resourceGroup, subscriptionName) (deriv(azure_microsoft_") {
			t.Errorf("query = %s", expr)
		}
	}
	if len(got.Resources) != 3 || got.Resources[0].Name != "Alpha" || got.Resources[1].Name != "vm-01" || got.Resources[2].Kind != "redis" {
		t.Fatalf("resources = %+v", got.Resources)
	}
	vm := got.Resources[1]
	if *vm.Values["cpu"] != 42 || *vm.Values["net_in"] != 100 {
		t.Errorf("vm values = cpu %v net_in %v", *vm.Values["cpu"], *vm.Values["net_in"])
	}
	if got.Kinds[0].Key != "vm" || got.Kinds[0].Count != 2 || len(got.Subscriptions) != 1 {
		t.Errorf("kinds = %+v subscriptions = %v", got.Kinds[0], got.Subscriptions)
	}
}

func TestAzureResourceChartsOnlyItsOwnSeries(t *testing.T) {
	f := &fakeQuerier{ranges: []rule{{contains: "percentage_cpu", series: []Series{{Labels: azureSample(vmID, "vm-01", 0).Labels, Points: []Point{{T: 1, V: 5}, {T: 2, V: 7}}}}}}}
	got, err := NewService(f).AzureResource(context.Background(), Ranges[0], vmID)
	if err != nil || got == nil {
		t.Fatalf("detail = %v, %v", got, err)
	}
	for _, expr := range f.asked {
		if !strings.Contains(expr, `azure_microsoft_compute_virtualmachines_`) || !strings.Contains(expr, `{resourceID="`+vmID+`"}`) {
			t.Errorf("query = %s", expr)
		}
	}
	if got.Resource.Name != "vm-01" || *got.Resource.Values["cpu"] != 7 || got.Series["cpu"][0].Name != "CPU" {
		t.Errorf("detail = %+v", got)
	}
	for _, id := range []string{"", "vm-01", vmID + `"}`, "/subscriptions/x/resourcegroups/a/providers/microsoft.web/sites/s"} {
		if _, err := NewService(f).AzureResource(context.Background(), Ranges[0], id); !errors.Is(err, ErrInvalidQuery) {
			t.Errorf("%q: err = %v", id, err)
		}
	}
	sqlID := "/subscriptions/00000000-0000-0000-0000-000000000002/resourcegroups/rg-one/providers/microsoft.sql/servers/srv-01/databases/orders"
	f = &fakeQuerier{ranges: []rule{{contains: "sql_servers_databases_cpu_percent", series: []Series{{Labels: azureSample(sqlID, "srv-01", 0).Labels, Points: []Point{{T: 1, V: 9}}}}}}}
	db, err := NewService(f).AzureResource(context.Background(), Ranges[0], sqlID)
	if err != nil || db == nil || db.Resource.Kind != "sql" || db.Resource.Name != "srv-01/orders" {
		t.Fatalf("sql database = %+v, %v", db, err)
	}
	empty, err := NewService(&fakeQuerier{}).AzureResource(context.Background(), Ranges[0], vmID)
	if err != nil || empty != nil {
		t.Errorf("unreported resource = %v, %v", empty, err)
	}
}

// TestLiveAzure reads the Azure page from a real Prometheus, as
// TestLiveQueries does for the workspace pages.
func TestLiveAzure(t *testing.T) {
	base := strings.TrimRight(os.Getenv("ARTEMIS_LIVE_PROMETHEUS_URL"), "/")
	if base == "" {
		t.Skip("ARTEMIS_LIVE_PROMETHEUS_URL not set")
	}
	svc := NewService(&Client{base: liveRoute(t, base) + "/prometheus", http: &http.Client{Timeout: 30 * time.Second}})
	page, err := svc.Azure(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	for _, kind := range page.Kinds {
		t.Logf("%s: %d", kind.Key, kind.Count)
	}
	dump(t, "azure", page)
	if len(page.Resources) == 0 {
		t.Fatal("no Azure resource")
	}
	detail, err := svc.AzureResource(context.Background(), Ranges[1], page.Resources[0].ID)
	if err != nil || detail == nil {
		t.Fatalf("detail = %v, %v", detail, err)
	}
	for key, lines := range detail.Series {
		t.Logf("%s: %d points", key, points(lines))
	}
	dump(t, "azure-resource", detail)
}

func TestAzureForecastsStorageOnlyWhenItGrows(t *testing.T) {
	id := func(name string) string {
		return "/subscriptions/x/resourcegroups/rg/providers/microsoft.dbforpostgresql/flexibleservers/" + name
	}
	f := &fakeQuerier{instant: []rule{
		{contains: "deriv(azure_microsoft_dbforpostgresql_flexibleservers_storage", samples: []Sample{
			azureSample(id("growing"), "growing", 1.0/86400), azureSample(id("flat"), "flat", 0), azureSample(id("shrinking"), "shrinking", -1.0/86400)}},
		{contains: "dbforpostgresql_flexibleservers_storage", samples: []Sample{azureSample(id("growing"), "growing", 80), azureSample(id("flat"), "flat", 50), azureSample(id("shrinking"), "shrinking", 50)}},
	}}
	got, err := NewService(f).Azure(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	for _, r := range got.Resources {
		if r.Name == "growing" && (r.StorageDaysLeft == nil || *r.StorageDaysLeft != 20) {
			t.Errorf("growing = %v", r.StorageDaysLeft)
		}
		if r.Name != "growing" && r.StorageDaysLeft != nil {
			t.Errorf("%s = %v", r.Name, *r.StorageDaysLeft)
		}
	}
}
