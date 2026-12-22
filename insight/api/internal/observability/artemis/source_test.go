package artemis

import (
	"context"
	"encoding/base64"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

const testRepo = "https://git.example.com/tfs/Team/Platform/_git/orders-api"

func TestSourceOfReadsVcsAndDatadogKeys(t *testing.T) {
	ref := SourceOf(map[string]string{"vcs.ref.head.revision": "ABCDEF1234567", "vcs.repository.url.full": testRepo + ".git"})
	if ref == nil || ref.Commit != "abcdef1234567" || ref.Repository != testRepo {
		t.Fatalf("vcs: %+v", ref)
	}
	if ref := SourceOf(map[string]string{"git.commit.sha": "0123456789abcdef0123456789abcdef01234567", "git.repository_url": testRepo}); ref == nil {
		t.Fatal("datadog keys")
	}
	for _, bad := range []map[string]string{{"vcs.ref.head.revision": "main", "vcs.repository.url.full": testRepo}, {"vcs.ref.head.revision": "abcdef1"}} {
		if SourceOf(bad) != nil {
			t.Fatalf("accepted %v", bad)
		}
	}
}

func TestOnlyAllowedTFSRepositoriesAreLinked(t *testing.T) {
	hosts := []string{"git.example.com"}
	base, repo, err := tfsRepo(testRepo, hosts)
	if err != nil || base != "https://git.example.com/tfs/Team/Platform" || repo != "orders-api" {
		t.Fatalf("%s %s %v", base, repo, err)
	}
	for _, bad := range []string{"https://evil.example/tfs/Team/X/_git/r", "http://git.example.com/tfs/Team/X/_git/r", "https://u:p@git.example.com/tfs/Team/X/_git/r",
		"https://git.example.com/tfs/Team/X/_git/r/extra", "https://git.example.com/tfs/Team/X", "javascript:alert(1)",
		"https://git.example.com:8443/tfs/Team/X/_git/r", "https://git.example.com/tfs/../X/_git/r", "https://git.example.com/tfs/%2e%2e/X/_git/r",
		"https://git.example.com/tfs/Team/X/_git/..", "https://git.example.com/tfs/Team/X/_git/%2e%2e%2fr"} {
		if _, _, err := tfsRepo(bad, hosts); err == nil {
			t.Errorf("allowed %s", bad)
		}
	}
	link := SourceLink(testRepo, "abcdef1", "src/main/java/a/B.java", 42)
	if !strings.HasPrefix(link, testRepo+"?") || !strings.Contains(link, "version=GCabcdef1") || !strings.Contains(link, "line=42") || !strings.Contains(link, "path=%2Fsrc%2Fmain%2Fjava%2Fa%2FB.java") {
		t.Fatal(link)
	}
}

func TestSourceSuffixes(t *testing.T) {
	got := SourceSuffixes("OrderService.java", "com.example.orders.OrderService.place")
	if got[0] != "com/example/orders/OrderService.java" || got[len(got)-1] != "OrderService.java" {
		t.Fatalf("java %v", got)
	}
	got = SourceSuffixes("/usr/src/app/dist/routes/orders.js", "handler")
	if got[0] != "dist/routes/orders.js" {
		t.Fatalf("node %v", got)
	}
	if SourceSuffixes("", "x") != nil {
		t.Fatal("empty")
	}
}

func TestResolveFindsThePathAndShowsLinesWithAToken(t *testing.T) {
	var auth string
	srv := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		auth = r.Header.Get("Authorization")
		if !strings.HasPrefix(r.URL.Path, "/tfs/Team/Platform/_apis/git/repositories/orders-api/items") || r.URL.Query().Get("versionDescriptor.version") != "abcdef1" {
			http.NotFound(w, r)
			return
		}
		if r.URL.Query().Get("recursionLevel") == "Full" {
			_, _ = w.Write([]byte(`{"value":[{"path":"/","isFolder":true},{"path":"/svc/src/test/java/com/example/orders/OrderService.java"},{"path":"/svc/src/main/java/com/example/orders/OrderService.java"}]}`))
			return
		}
		if r.URL.Query().Get("path") != "/svc/src/main/java/com/example/orders/OrderService.java" {
			http.NotFound(w, r)
			return
		}
		var b strings.Builder
		for i := 1; i <= 50; i++ {
			b.WriteString("line ")
			b.WriteString(strings.Repeat("x", i%3))
			b.WriteString("\\n")
		}
		_, _ = w.Write([]byte(`{"content":"` + b.String() + `"}`))
	}))
	defer srv.Close()
	host := strings.TrimPrefix(srv.URL, "https://")
	repo := "https://" + host + "/tfs/Team/Platform/_git/orders-api"
	r := NewSourceReader([]string{host}, func() string { return "secret-token" }).WithClient(srv.Client())
	got, err := r.Resolve(context.Background(), SourceRef{Repository: repo, Commit: "abcdef1"}, "OrderService.java", "com.example.orders.OrderService.place", 42)
	if err != nil {
		t.Fatal(err)
	}
	if !got.Exact || got.Path != "svc/src/main/java/com/example/orders/OrderService.java" || got.Start != 37 || len(got.Lines) != 11 {
		t.Fatalf("%+v", got)
	}
	if auth != "Basic "+base64.StdEncoding.EncodeToString([]byte(":secret-token")) {
		t.Fatal("token not sent as basic auth")
	}
	noToken := NewSourceReader([]string{host}, func() string { return "" })
	guess, err := noToken.Resolve(context.Background(), SourceRef{Repository: repo, Commit: "abcdef1"}, "OrderService.java", "com.example.orders.OrderService.place", 42)
	if err != nil || guess.Exact || len(guess.Lines) != 0 || guess.Reason == "" || !strings.Contains(guess.URL, "com%2Fexample%2Forders%2FOrderService.java") {
		t.Fatalf("%+v %v", guess, err)
	}
}

// The trace rows keep the commit and repository, so an issue read from a real
// trace (not a hand-made TraceDetail) finds the code it ran.
func TestTraceRowsKeepTheCommitForSourceOf(t *testing.T) {
	resource := map[string]string{"service.name": "orders", "k8s.pod.name": "orders-1", "process.pid": "1",
		"vcs.ref.head.revision": "2d520744c5584d4b8c585af63223c7c55de7bd5b", "vcs.repository.url.full": testRepo}
	row, _, _ := spanRowOf(resource, otlpSpan{Name: "GET /checkout", StartTimeUnixNano: "1", EndTimeUnixNano: "2"})
	if _, ok := row.Resource["process.pid"]; ok {
		t.Fatal("kept a resource key outside the list")
	}
	detail := &TraceDetail{Spans: []SpanRow{row}}
	ref := detail.sourceOf("orders")
	if ref == nil || ref.Commit != "2d520744c5584d4b8c585af63223c7c55de7bd5b" || ref.Repository != testRepo {
		t.Fatalf("source from a trace row: %+v (resource %v)", ref, row.Resource)
	}
}

// A trace with the client span that saw the call fail and the server span
// that threw: the server's issue shows the server's stack.
func TestTakeExceptionPrefersTheIssuesOperation(t *testing.T) {
	exception := func(msg, stack string) []SpanEvent {
		return []SpanEvent{{Name: "exception", Attributes: map[string]string{"exception.type": "Error", "exception.message": msg, "exception.stacktrace": stack}}}
	}
	detail := &TraceDetail{Spans: []SpanRow{
		{Service: "shop", Name: "GET", Error: true, Events: exception("socket hang up", "at socketCloseListener")},
		{Service: "shop", Name: "GET /checkout", Error: true, Events: exception("cart has no customer", "at priceOf (server.js:14:11)")},
	}}
	var s Service
	out := &IssueDetail{}
	if !s.takeException(out, detail, IssueRef{Service: "shop", Operation: "GET /checkout"}) || out.ExceptionMessage != "cart has no customer" {
		t.Fatalf("server issue got %q", out.ExceptionMessage)
	}
	out = &IssueDetail{}
	if !s.takeException(out, detail, IssueRef{Service: "shop", Operation: "GET"}) || out.ExceptionMessage != "socket hang up" {
		t.Fatalf("client issue got %q", out.ExceptionMessage)
	}
	// No span named like the operation: any error span of the service still answers.
	out = &IssueDetail{}
	if !s.takeException(out, detail, IssueRef{Service: "shop", Operation: "POST /other"}) || out.ExceptionMessage == "" {
		t.Fatal("fallback to the service's error span")
	}
}

func TestSourceReaderStaysOnItsHost(t *testing.T) {
	reached := false
	other := httptest.NewTLSServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { reached = true }))
	defer other.Close()
	srv := httptest.NewTLSServer(http.RedirectHandler(other.URL, http.StatusFound))
	defer srv.Close()
	host := strings.TrimPrefix(srv.URL, "https://")
	r := NewSourceReader([]string{host}, func() string { return "secret-token" })
	r.client.Transport = srv.Client().Transport
	got, err := r.Resolve(context.Background(), SourceRef{Repository: "https://" + host + "/tfs/Team/X/_git/r", Commit: "abcdef1"}, "a/b.go", "", 1)
	if err != nil || got.Exact || reached {
		t.Fatalf("followed a redirect to another host: %+v %v", got, err)
	}
}

func TestOnlyCodeATraceRanIsShown(t *testing.T) {
	const repo, commit = "https://git.example.com/tfs/Shop/_git/orders", "0123456789abcdef0123456789abcdef01234567"
	detail := &TraceDetail{TraceID: "t1", Spans: []SpanRow{{Service: "web"}, {Service: "orders",
		Resource: map[string]string{"vcs.repository.url.full": repo + ".git", "vcs.ref.head.revision": strings.ToUpper(commit)}}}}
	if ref := detail.sourceOf("orders"); ref == nil || ref.TraceID != "t1" || !detail.Ran(*ref) {
		t.Fatalf("its own code: %+v", ref)
	}
	for _, code := range []SourceRef{
		{Repository: "https://git.example.com/tfs/Shop/_git/payroll", Commit: commit},
		{Repository: repo, Commit: "ffffffffffffffffffffffffffffffffffffffff"},
		{Repository: repo, Commit: "main"}, {},
	} {
		if detail.Ran(code) {
			t.Errorf("%+v is not in the trace", code)
		}
	}
	if (*TraceDetail)(nil).Ran(SourceRef{Repository: repo, Commit: commit}) {
		t.Error("no trace ran anything")
	}
}
