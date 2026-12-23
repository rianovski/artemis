package artemis

import (
	"strings"
	"testing"
	"time"
)

func TestNormalizeTraceID(t *testing.T) {
	full := "01bb1fe8aec860cc0fceaa8bf5c6332f"
	cases := map[string]string{
		full:                                   full,
		"1bb1fe8aec860cc0fceaa8bf5c6332f":      full, // Tempo dropped the leading zero
		"  01BB1FE8AEC860CC0FCEAA8BF5C6332F ":  full,
		"0x01bb1fe8aec860cc0fceaa8bf5c6332f":   full,
		"00-" + full + "-00f067aa0ba902b7-01":  full,
		"01bb1fe8-aec8-60cc-0fce-aa8bf5c6332f": full,
		"0fceaa8bf5c6332f":                     "00000000000000000fceaa8bf5c6332f",
		"not-a-trace":                          "not-a-trace",
		"abc":                                  "abc",
	}
	for in, want := range cases {
		if got := NormalizeTraceID(in); got != want {
			t.Errorf("NormalizeTraceID(%q) = %q, want %q", in, got, want)
		}
	}
	if ValidTraceID(NormalizeTraceID("abc")) {
		t.Error("a 3-character id must stay invalid")
	}
}

func TestSpanIDHex(t *testing.T) {
	for in, want := range map[string]string{"fJUEVKdI4cI=": "7c950454a748e1c2", "7c950454a748e1c2": "7c950454a748e1c2", "": "", "s1": "s1"} {
		if got := spanIDHex(in); got != want {
			t.Errorf("spanIDHex(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestCommentedService(t *testing.T) {
	if got := commentedService("/*ddps='demo-shop-be-parameter-management-system',dddbs='x'*/ select 1"); got != "demo-shop-be-parameter-management-system" {
		t.Errorf("got %q", got)
	}
	if got := commentedService("select 1"); got != "" {
		t.Errorf("got %q", got)
	}
}

func TestTraceIDSearchAndLines(t *testing.T) {
	full := "195a5bcf7a414dceff6f44fd1f85f97f"
	for _, q := range []string{full, "trace_id:" + full, " 195a5bcf 7a414dce ff6f44fd 1f85f97f ", "trace_id:\"" + full + "\""} {
		if got := traceIDSearch(q); got != full {
			t.Errorf("traceIDSearch(%q) = %q", q, got)
		}
	}
	if traceIDSearch("service:checkout") != "" || traceIDSearch("abc") != "" {
		t.Error("a non-id search must not be taken as a trace id")
	}
	for _, line := range []string{"2026-11-17 INFO [trace_id=" + full + "] done", "x traceId=" + full + ", spanId=1", "a traceID=" + strings.ToUpper(full)} {
		if got := traceIDInLine(line); got != full {
			t.Errorf("traceIDInLine(%q) = %q", line, got)
		}
	}
}

func TestNewestFirstWindows(t *testing.T) {
	got := newestFirstWindows(24 * time.Hour)
	want := []time.Duration{5 * time.Minute, 20 * time.Minute, 80 * time.Minute, 320 * time.Minute, 1280 * time.Minute, 24 * time.Hour}
	if len(got) != len(want) {
		t.Fatalf("windows = %v", got)
	}
	for i := range want {
		if got[i] != want[i] {
			t.Fatalf("windows = %v, want %v", got, want)
		}
	}
	if w := newestFirstWindows(5 * time.Minute); len(w) != 1 || w[0] != 5*time.Minute {
		t.Errorf("5m range = %v", w)
	}
}

func TestClampLastPoint(t *testing.T) {
	in := []Series{{Points: []Point{{T: 100, V: 1}, {T: 200, V: 2}}}, {Points: []Point{{T: 100, V: 1}}}}
	out := clampLastPoint(in, 150)
	if out[0].Points[1].T != 150 || out[0].Points[1].V != 2 {
		t.Errorf("last point = %+v", out[0].Points[1])
	}
	if out[1].Points[0].T != 100 {
		t.Errorf("a point before now moved: %+v", out[1].Points[0])
	}
}

func TestDBCallName(t *testing.T) {
	if got := dbCallName("SELECT shop", map[string]string{"db.sql.table": "orders"}); got != "SELECT shop.orders" {
		t.Errorf("got %q", got)
	}
	if got := dbCallName("SELECT orders", map[string]string{"db.collection.name": "orders"}); got != "SELECT orders" {
		t.Errorf("table repeated: %q", got)
	}
	if got := dbCallName("SELECT shop", nil); got != "SELECT shop" {
		t.Errorf("no table: %q", got)
	}
}

func TestDBCallNameFromStatement(t *testing.T) {
	a := map[string]string{"db.statement": "SELECT id FROM \"customers\" c JOIN orders o ON o.c = c.id WHERE id = $1"}
	if got := dbCallName("shopm-demo-shopv2-uat", a); got != "shopm-demo-shopv2-uat.customers" {
		t.Errorf("got %q", got)
	}
}

func TestBucketIncrease(t *testing.T) {
	if got := bucketIncrease("m{a=\"b\"}", "", time.Hour); got != `increase(m{a="b"}[1h])` {
		t.Errorf("1h = %s", got)
	}
	if got := bucketIncrease("m", "", 24*time.Hour); got != "(clamp_min(m - m offset 1d, 0) or m)" && got != "(clamp_min(m - m offset 24h, 0) or m)" {
		t.Errorf("24h = %s", got)
	}
}

func TestJoinSeries(t *testing.T) {
	a := []Series{{Labels: map[string]string{"s": "x"}, Points: []Point{{T: 1, V: 1}, {T: 2, V: 2}}}}
	b := []Series{{Labels: map[string]string{"s": "x"}, Points: []Point{{T: 2, V: 9}, {T: 3, V: 3}}}, {Labels: map[string]string{"s": "y"}, Points: []Point{{T: 3, V: 1}}}}
	out := joinSeries([][]Series{a, b})
	if len(out) != 2 || len(out[0].Points) != 3 || out[0].Points[1].V != 2 || out[0].Points[2].T != 3 {
		t.Fatalf("joined = %+v", out)
	}
}

func TestWithTable(t *testing.T) {
	for name, want := range map[string]string{
		"SELECT":                        "SELECT branch",
		"SELECT shopm-demo-shopv2-sit":  "SELECT shopm-demo-shopv2-sit.branch",
		"shopm-demo-shopv2-sit":         "shopm-demo-shopv2-sit.branch",
		"SELECT shop.prices":            "SELECT shop.prices · branch",
		"postgresql SELECT shop orders": "postgresql SELECT shop orders · branch",
	} {
		if got := withTable(name, "branch"); got != want {
			t.Errorf("withTable(%q) = %q, want %q", name, got, want)
		}
	}
}
