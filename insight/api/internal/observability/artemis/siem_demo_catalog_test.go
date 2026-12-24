package artemis

import (
	"bytes"
	"encoding/json"
	"os"
	"testing"
)

// The demo shows the product's own rules from a copy of them.
// ARTEMIS_UPDATE_DEMO=1 go test -run TestSiemDemoCatalog writes the copy anew.
const siemDemoCatalog = "../../../../web/src/demo/siemRules.json"

func TestSiemDemoCatalogIsTheProducts(t *testing.T) {
	var want bytes.Buffer
	enc := json.NewEncoder(&want)
	enc.SetEscapeHTML(false)
	enc.SetIndent("", " ")
	if err := enc.Encode(map[string]any{"agent": SiemRules, "built_in": SiemBuiltinRules(), "sources": SiemSources(), "tactics": siemTactics}); err != nil {
		t.Fatal(err)
	}
	if os.Getenv("ARTEMIS_UPDATE_DEMO") != "" {
		if err := os.WriteFile(siemDemoCatalog, want.Bytes(), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	got, err := os.ReadFile(siemDemoCatalog)
	if os.IsNotExist(err) {
		t.Skip("the web app is not beside the API here")
	}
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(got, want.Bytes()) {
		t.Fatal("web/src/demo/siemRules.json is behind the rules: run ARTEMIS_UPDATE_DEMO=1 go test -run TestSiemDemoCatalog")
	}
}
