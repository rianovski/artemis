package artemis

import (
	"reflect"
	"testing"
)

func TestCleanOrigins(t *testing.T) {
	got, err := CleanOrigins([]string{" https://Shop.example.com/ ", "http://localhost:5173", "https://shop.example.com"})
	if err != nil || !reflect.DeepEqual(got, []string{"http://localhost:5173", "https://shop.example.com"}) {
		t.Fatalf("CleanOrigins = %v %v", got, err)
	}
	for _, bad := range []string{"http://shop.example.com", "https://shop", "https://a.b/path", "javascript:alert(1)", "https://*.example.com", "https://a.b?x=1"} {
		if _, err := CleanOrigins([]string{bad}); err == nil {
			t.Errorf("CleanOrigins accepted %q", bad)
		}
	}
}

// The revision only moves when what the hub would write moves.
func TestHubAppsRevision(t *testing.T) {
	a := []HubApp{{Name: "x", Cluster: "mobile", Project: "x", Origins: []string{}, KeySHA256: []string{"aa"}}}
	b := []HubApp{{Name: "x", Cluster: "mobile", Project: "x", Origins: []string{}, KeySHA256: []string{"aa"}}}
	if HubAppsRevision(a) != HubAppsRevision(b) || HubAppsRevision(a) == HubAppsRevision(nil) {
		t.Fatal("revision is not a function of the list")
	}
	b[0].KeySHA256 = append(b[0].KeySHA256, "bb")
	if HubAppsRevision(a) == HubAppsRevision(b) {
		t.Fatal("a new key did not change the revision")
	}
}

// A cluster project never takes a mobile or web app's name; the intake finds
// apps by name.
func TestUniqueAppNames(t *testing.T) {
	apps := uniqueAppNames([]HubApp{
		{Name: "shop", Cluster: "shop", Project: "shop"},
		{Name: "demo-shop-dev", Cluster: "demo-shop-dev", Project: "demo-shop-dev"},
		{Name: "shop", Cluster: "web", Project: "shop"},
	}, []bool{true, true, false})
	names := []string{apps[0].Name, apps[1].Name, apps[2].Name}
	if !reflect.DeepEqual(names, []string{"shop-shop", "demo-shop-dev", "shop"}) {
		t.Fatalf("names = %v", names)
	}
}
