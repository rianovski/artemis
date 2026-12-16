package artemis

import (
	"archive/zip"
	"bytes"
	"context"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// testdata/dsym holds the dSYM of a small C program built for the iOS
// simulator (arm64) with clang -g and dsymutil:
//
//	2 static int checkout(int n) {      // 0x100000498
//	4     if (n > 3) return *p;         // 0x1000004a8
//	7 int submitOrder(int n) {          // 0x100000470
//	8     return checkout(n) + 1;       // the call returns to 0x10000048c
const (
	fixtureUUID  = "CE376F17D57A3DD2A396A58757AF627F"
	fixtureDWARF = "testdata/dsym/Orders.app.dSYM/Contents/Resources/DWARF/Orders"
	// Inline is built with -O2: checkout (line 3) is inlined into
	// submitOrder (line 6) at 0x1000004c0.
	inlineUUID  = "0285D799B7B437CC992C668CD2E1F235"
	inlineDWARF = "testdata/dsym/Inline.app.dSYM/Contents/Resources/DWARF/Inline"
)

// dsymZip is the fixture as a pipeline publishes it: dSYMs/<App>.dSYM/...
func dsymZip(t *testing.T) *zip.Reader {
	t.Helper()
	raw, err := os.ReadFile(fixtureDWARF)
	if err != nil {
		t.Fatal(err)
	}
	inline, err := os.ReadFile(inlineDWARF)
	if err != nil {
		t.Fatal(err)
	}
	var buf bytes.Buffer
	zw := zip.NewWriter(&buf)
	for name, body := range map[string][]byte{
		"artemis-dsym/Orders.app.dSYM/Contents/Resources/DWARF/Orders": raw,
		"artemis-dsym/Orders.app.dSYM/Contents/Info.plist":             []byte("<plist/>"),
		"artemis-dsym/Inline.app.dSYM/Contents/Resources/DWARF/Inline": inline,
		"artemis-dsym/../evil/Contents/Resources/DWARF/x":              raw,
	} {
		w, _ := zw.Create(name)
		w.Write(body)
	}
	zw.Close()
	zr, err := zip.NewReader(bytes.NewReader(buf.Bytes()), int64(buf.Len()))
	if err != nil {
		t.Fatal(err)
	}
	return zr
}

func TestDsymsAreUnpackedAndIndexedByUUID(t *testing.T) {
	dir := t.TempDir()
	target := filepath.Join(dir, "dsym-app-42")
	if err := unpackDsyms(dsymZip(t), dir, target); err != nil {
		t.Fatal(err)
	}
	index, err := readDsymIndex(target)
	if err != nil || len(index.files) != 2 || index.files[fixtureUUID] == "" || index.files[inlineUUID] == "" ||
		index.images["Orders"] != fixtureUUID || index.images["Inline"] != inlineUUID {
		t.Fatalf("index = %v, %v (a path with .. is never unpacked)", index, err)
	}
	if entries, _ := os.ReadDir(dir); len(entries) != 1 {
		t.Fatalf("a partial directory was left: %v", entries)
	}
}

func TestAnIOSStackIsSymbolicatedWithTheBuildsDsym(t *testing.T) {
	dir := t.TempDir()
	target := filepath.Join(dir, "d")
	if err := unpackDsyms(dsymZip(t), dir, target); err != nil {
		t.Fatal(err)
	}
	// Loaded at 0x104a20000 (ASLR): file address = address - load + 0x100000000.
	stack := strings.Join([]string{
		"0   Orders                              0x0000000104a204a8 Orders + 1192",
		"1   Orders                              0x0000000104a2048c Orders + 1164",
		"2   libsystem_c.dylib                   0x00000001802a1f00 abort + 12",
		"3   Other                               0x0000000105000010 Other + 16",
		"Binary Images:",
		"0x0000000104a20000 Orders <" + fixtureUUID + ">",
		"0x0000000105000000 Other <00000000000000000000000000000001>",
		"",
	}, "\n")
	if !hasBinaryImages(stack) {
		t.Fatal("an SDK stack was not recognised")
	}
	got, named := symbolicate(stack, target)
	if !named {
		t.Fatalf("nothing named:\n%s", got)
	}
	lines := strings.Split(got, "\n")
	if len(lines) != 4 {
		t.Fatalf("the images section stays out of the shown stack:\n%s", got)
	}
	want := []string{
		"0   Orders                              0x0000000104a204a8 checkout (standby-orders.c:4)",
		// A return address is looked up one byte back: the call, not what follows.
		"1   Orders                              0x0000000104a2048c submitOrder (standby-orders.c:8)",
		"2   libsystem_c.dylib                   0x00000001802a1f00 abort + 12",
		"3   Other                               0x0000000105000010 Other + 16",
	}
	for i := range want {
		if lines[i] != want[i] {
			t.Errorf("frame %d = %q, want %q", i, lines[i], want[i])
		}
	}
}

func TestADsymOfAnotherBuildNamesNothing(t *testing.T) {
	dir := t.TempDir()
	target := filepath.Join(dir, "d")
	if err := unpackDsyms(dsymZip(t), dir, target); err != nil {
		t.Fatal(err)
	}
	stack := "0 Orders 0x0000000104a204a8 Orders + 1192\nBinary Images:\n0x0000000104a20000 Orders <11111111111111111111111111111111>\n"
	if got, named := symbolicate(stack, target); named || got != stack {
		t.Fatalf("a UUID mismatch must leave the stack as sent: %v\n%s", named, got)
	}
}

type fakeSymbols struct {
	fixedMappings
	dir string
	err error
}

func (f fakeSymbols) DsymDir(context.Context, string, string) (string, error) { return f.dir, f.err }

func TestRetraceSymbolicatesIOSStacksAndSaysWhenItCannot(t *testing.T) {
	dir := t.TempDir()
	target := filepath.Join(dir, "d")
	if err := unpackDsyms(dsymZip(t), dir, target); err != nil {
		t.Fatal(err)
	}
	stack := "0 Orders 0x0000000104a204a8 Orders + 1192\nBinary Images:\n0x0000000104a20000 Orders <" + fixtureUUID + ">\n"
	s := NewService(nil).WithMobileMappings(fakeSymbols{dir: target})
	if _, out, state := s.retrace(context.Background(), "orders", "42", "SIGSEGV", stack); state != R8Done || !strings.Contains(out, "checkout (standby-orders.c:4)") {
		t.Fatalf("state %q:\n%s", state, out)
	}
	s = NewService(nil).WithMobileMappings(fakeSymbols{err: ErrMappingPending})
	if _, out, state := s.retrace(context.Background(), "orders", "43", "SIGSEGV", stack); state != R8Pending || out != stack {
		t.Fatalf("pending: %q", state)
	}
	s = NewService(nil).WithMobileMappings(fakeSymbols{err: ErrNoMapping})
	if _, _, state := s.retrace(context.Background(), "orders", "44", "SIGSEGV", stack); state != R8Missing {
		t.Fatalf("missing: %q", state)
	}
}

func TestAnInlinedFunctionIsShownAboveItsCaller(t *testing.T) {
	dir := t.TempDir()
	target := filepath.Join(dir, "d")
	if err := unpackDsyms(dsymZip(t), dir, target); err != nil {
		t.Fatal(err)
	}
	stack := "0   Inline   0x00000001002004c0 Inline + 1216\nBinary Images:\n0x0000000100200000 Inline <" + inlineUUID + ">\n"
	got, named := symbolicate(stack, target)
	want := "0   Inline   0x00000001002004c0 checkout (standby-inline.c:3) [inlined]\n" +
		"0   Inline   0x00000001002004c0 submitOrder (standby-inline.c:6)"
	if !named || got != want {
		t.Fatalf("got\n%s\nwant\n%s", got, want)
	}
}

// SDKs before 0.3.1 send no Binary Images, but a stripped release build's
// frames say where they lie in their image ("Orders + 1192").
func TestAStackWithoutBinaryImagesIsSymbolicatedFromItsOffsets(t *testing.T) {
	dir := t.TempDir()
	target := filepath.Join(dir, "d")
	if err := unpackDsyms(dsymZip(t), dir, target); err != nil {
		t.Fatal(err)
	}
	stack := "0   Orders   0x0000000104a204a8 Orders + 1192\n" +
		"1   Orders   0x0000000104a2048c Orders + 1164\n" +
		"2   UIKitCore   0x0000000186313300 UIApplicationMain + 124"
	if !hasBinaryImages(stack) {
		t.Fatal("an offset stack is not routed to the dSYMs")
	}
	got, named := symbolicate(stack, target)
	want := "0   Orders   0x0000000104a204a8 checkout (standby-orders.c:4)\n" +
		"1   Orders   0x0000000104a2048c submitOrder (standby-orders.c:8)\n" +
		"2   UIKitCore   0x0000000186313300 UIApplicationMain + 124"
	if !named || got != want {
		t.Fatalf("got\n%s", got)
	}
	if hasBinaryImages("at com.acme.Orders.of(Orders.kt:12)\n2   UIKitCore   0x0000000186313300 UIApplicationMain + 124") {
		t.Fatal("named frames alone are not a symbolication job")
	}
}

// A stripped binary still exports a few symbols, and backtrace names a frame
// by the nearest one ("main + 182344"); the dSYM's symbol table places it.
func TestAFrameNamedByANearbySymbolIsPlacedFromTheSymbolTable(t *testing.T) {
	dir := t.TempDir()
	target := filepath.Join(dir, "d")
	if err := unpackDsyms(dsymZip(t), dir, target); err != nil {
		t.Fatal(err)
	}
	// submitOrder is at 0x100000470; + 28 is the return address after the call.
	stack := "0   Orders   0x0000000104a204a8 Orders + 1192\n1   Orders   0x0000000104a2048c submitOrder + 28"
	got, named := symbolicate(stack, target)
	if !named || !strings.HasSuffix(got, "1   Orders   0x0000000104a2048c submitOrder (standby-orders.c:8)") {
		t.Fatalf("got\n%s", got)
	}
}

func TestANamedDebugStackSaysNothingWithoutADsym(t *testing.T) {
	stack := "0   Orders   0x0000000104a204a8 $s6Orders8CheckoutO6submityyFZ + 64\n1   UIKitCore   0x0000000186313300 UIApplicationMain + 124"
	s := NewService(nil).WithMobileMappings(fakeSymbols{err: ErrNoMapping})
	if _, out, state := s.retrace(context.Background(), "orders", "44", "SIGTRAP", stack); state != "" || out != stack {
		t.Fatalf("state %q: a named stack is not 'unreadable'", state)
	}
	s = NewService(nil).WithMobileMappings(fakeSymbols{err: ErrNoMapping})
	if _, _, state := s.retrace(context.Background(), "orders", "45", "SIGTRAP", "0   Orders   0x0000000104a204a8 Orders + 1192"); state != R8Missing {
		t.Fatalf("an address-only stack without dSYMs = %q", state)
	}
}
