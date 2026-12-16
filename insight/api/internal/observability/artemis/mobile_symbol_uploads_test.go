package artemis

import (
	"bytes"
	"compress/gzip"
	"context"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// uploadedOnly is a store with no git behind it: anything not uploaded is missing.
func uploadedOnly(t *testing.T) *TFSMappings {
	t.Helper()
	return NewTFSMappings("", "", func() string { return "" }, nil).WithUploads(t.TempDir())
}

func TestAnUploadedMappingRetracesWithoutAPipelineArtifact(t *testing.T) {
	m := uploadedOnly(t)
	s := (&Service{}).WithMobileMappings(m)
	stack := "a.f: order failed\n\tat a.b.c(SourceFile:2)"
	if _, _, state := s.retrace(context.Background(), "orders", "8f2c-uuid", "a.f", stack); state != R8Missing {
		t.Fatalf("before the upload: %q", state)
	}
	var gz bytes.Buffer
	w := gzip.NewWriter(&gz)
	w.Write([]byte(sampleMapping))
	w.Close()
	if err := m.StoreMapping("orders", "8f2c-uuid", &gz); err != nil {
		t.Fatal(err)
	}
	typ, out, state := s.retrace(context.Background(), "orders", "8f2c-uuid", "a.f", stack)
	if state != R8Done || typ != "com.example.app.OrderFailed" || !strings.Contains(out, "OrderScreen.submit(OrderScreen.kt:41)") {
		t.Fatalf("after the upload: %q %q %q", state, typ, out)
	}
	// Another app's build of the same id is not this one.
	if _, _, state := s.retrace(context.Background(), "billing", "8f2c-uuid", "a.f", stack); state != R8Missing {
		t.Fatalf("another app read it: %q", state)
	}
	// Sent as plain text, it replaces the first.
	if err := m.StoreMapping("orders", "8f2c-uuid", strings.NewReader(sampleMapping)); err != nil {
		t.Fatal(err)
	}
}

func TestAnUploadThatIsNoMappingIsRefusedAndKeepsTheOldOne(t *testing.T) {
	m := uploadedOnly(t)
	if err := m.StoreMapping("orders", "41", strings.NewReader(sampleMapping)); err != nil {
		t.Fatal(err)
	}
	for _, body := range []string{"", "hello", "<html>not a mapping</html>", "PK\x03\x04zip"} {
		if err := m.StoreMapping("orders", "41", strings.NewReader(body)); !errors.Is(err, ErrSymbolContent) {
			t.Errorf("%q: %v", body, err)
		}
	}
	if p, _ := m.MappingFile(context.Background(), "orders", "41"); p == "" {
		t.Fatal("a refused upload removed the good one")
	}
	for _, build := range []string{"", "../x", "a/b", ".hidden", strings.Repeat("9", 65)} {
		if err := m.StoreMapping("orders", build, strings.NewReader(sampleMapping)); !errors.Is(err, ErrSymbolBuild) {
			t.Errorf("build %q: %v", build, err)
		}
	}
}

func TestUploadedDsymsSymbolicateAndAReplacementIsWhole(t *testing.T) {
	m := uploadedOnly(t)
	if err := m.StoreDsyms("orders-ios", "1207", dsymZip(t)); err != nil {
		t.Fatal(err)
	}
	dir, err := m.DsymDir(context.Background(), "orders-ios", "1207")
	if err != nil || dir == "" {
		t.Fatalf("dsym dir %q %v", dir, err)
	}
	stack := "0 Orders 0x0000000104a204a8 Orders + 1192\nBinary Images:\n0x0000000104a20000 Orders <" + fixtureUUID + ">\n"
	if out, named := symbolicate(stack, dir); !named || strings.Contains(out, "Orders + 1192") {
		t.Fatalf("not named:\n%s", out)
	}
	if err := m.StoreDsyms("orders-ios", "1207", dsymZip(t)); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(dir, "index")); err != nil {
		t.Fatal("the replacement left no index")
	}
	entries, _ := os.ReadDir(filepath.Dir(dir))
	if len(entries) != 1 {
		t.Fatalf("leftovers beside the dSYMs: %v", entries)
	}
}

func TestOldUploadsArePruned(t *testing.T) {
	m := uploadedOnly(t)
	if err := m.StoreMapping("orders", "1", strings.NewReader(sampleMapping)); err != nil {
		t.Fatal(err)
	}
	old := filepath.Dir(m.uploaded("orders", "1", "mapping.txt.gz"))
	stale := time.Now().Add(-symbolUploadsKeepFor - time.Hour)
	os.Chtimes(old, stale, stale)
	if err := m.StoreMapping("orders", "2", strings.NewReader(sampleMapping)); err != nil {
		t.Fatal(err)
	}
	if m.uploaded("orders", "1", "mapping.txt.gz") != "" || m.uploaded("orders", "2", "mapping.txt.gz") == "" {
		t.Fatal("pruning kept the old build or dropped the new one")
	}
}

func TestAStackWithoutABuildIdFindsItsUploadedDsymByImageUUID(t *testing.T) {
	m := uploadedOnly(t)
	s := (&Service{}).WithMobileMappings(m)
	stack := "0   Orders   0x0000000104a204a8 Orders + 1192\nBinary Images:\n0x0000000104a20000 Orders <" + fixtureUUID + ">\n"
	if _, _, state := s.retrace(context.Background(), "orders-ios", "", "", stack); state != R8Missing {
		t.Fatalf("before the upload: %q", state)
	}
	// The build phase found no ArtemisBuild and uploaded under the binary's UUID.
	if err := m.StoreDsyms("orders-ios", fixtureUUID, dsymZip(t)); err != nil {
		t.Fatal(err)
	}
	_, out, state := s.retrace(context.Background(), "orders-ios", "", "", stack)
	if state != R8Done || strings.Contains(out, "Orders + 1192") {
		t.Fatalf("by UUID: %q\n%s", state, out)
	}
	// A pipeline build id that has no upload of its own still finds it.
	if _, _, state := s.retrace(context.Background(), "orders-ios", "9001", "", stack); state != R8Done {
		t.Fatalf("with a build id: %q", state)
	}
	// Another app never reads it.
	if _, _, state := s.retrace(context.Background(), "billing-ios", "", "", stack); state != R8Missing {
		t.Fatalf("another app: %q", state)
	}
}
