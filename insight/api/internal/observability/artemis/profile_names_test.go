package artemis

import (
	"context"
	"strings"
	"testing"
	"time"
)

func TestFrameNames(t *testing.T) {
	for in, want := range map[string]string{
		"finish_task_switch.isra.0":         "finish_task_switch",
		"unmap_region.constprop.0":          "unmap_region",
		"link_path_walk.part.0.constprop.0": "link_path_walk",
		"pthread_cond_signal@@GLIBC_2.3.2":  "pthread_cond_signal",
		"net/http.(*conn).serve":            "net/http.(*conn).serve",
		"_ZN2v88internal10ParserBaseINS0_9PreParserEE20ParseStandardForLoopEiPNS0_8ZoneListE.isra.0": "v8::internal::ParserBase::ParseStandardForLoop",
		"_ZN2v88internal12_GLOBAL__N_15StartEv":                                                      "v8::internal::(anonymous)::Start",
		"_ZNK4node6Buffer4SizeEv":                                                                    "node::Buffer::Size",
		"_ZNSt6vectorIiE4sizeEv":                                                                     "std::vector::size",
		"_ZN3FooC2Ev":                                                                                "Foo::Foo",
		"_ZN3FooD1Ev":                                                                                "Foo::~Foo",
		"_Z3bari":                                                                                    "bar",
		"_ZL3bazv":                                                                                   "baz",
		"_ZN3FooplERKS_":                                                                             "_ZN3FooplERKS_",
		"_Zgarbage":                                                                                  "_Zgarbage",
	} {
		if got := frameName(in); got != want {
			t.Errorf("frameName(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestRecursionDoesNotPassAHundredPercent(t *testing.T) {
	f := &Flamebearer{Names: []string{"total", "walk", "leaf"}, Total: 10, Levels: [][]int64{{0, 10, 0, 0}, {0, 10, 0, 1}, {0, 10, 2, 1}, {0, 8, 8, 2}}}
	self, total := selfByName(f, flameNodes(f))
	if total["walk"] != 10 || self["walk"] != 2 || total["leaf"] != 8 {
		t.Fatalf("self %v total %v", self, total)
	}
}

func TestProfileFilterStaysInTheWorkspace(t *testing.T) {
	f := &fakeProfiler{services: []string{"orders"}, flame: &Flamebearer{Names: []string{"total", "work"}, Total: 4, Levels: [][]int64{{0, 4, 0, 0}, {0, 4, 4, 1}}}}
	s := NewService(f)
	r, _ := ParseRange("1h")
	got, err := s.ProfileFor(context.Background(), demo, r, "orders", "cpu", ProfileFilter{Pod: "orders-1", TraceID: "ABCDEF0123456789", Baseline: "week"})
	if err != nil || got.Baseline != "week" {
		t.Fatalf("%+v %v", got, err)
	}
	found := false
	for _, selector := range f.selectors {
		if !strings.Contains(selector, `cluster="`) || !strings.Contains(selector, `project="`) {
			t.Fatalf("selector leaves the workspace: %s", selector)
		}
		found = found || strings.Contains(selector, `pod="orders-1",trace_id="abcdef0123456789"`)
	}
	if !found {
		t.Fatalf("filter missing: %v", f.selectors)
	}
	for _, bad := range []ProfileFilter{{TraceID: "nope"}, {Pod: `a"}`}, {Baseline: "year"}} {
		if _, err := s.ProfileFor(context.Background(), demo, r, "orders", "cpu", bad); err != ErrInvalidQuery {
			t.Fatalf("%+v: %v", bad, err)
		}
	}
	start := time.Unix(1000000, 0)
	if got := (ProfileFilter{Baseline: "day"}).baselineStart(start, time.Hour); !got.Equal(start.Add(-24 * time.Hour)) {
		t.Fatalf("day baseline %v", got)
	}
}
