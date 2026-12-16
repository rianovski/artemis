package httpapi

import (
	"go/ast"
	"go/parser"
	"go/token"
	"os"
	"regexp"
	"slices"
	"strconv"
	"testing"
)

// observabilitySubs reads the handler's source for every value it compares
// its sub-path with. A path the handler serves but the router does not know
// answers 404 in production while the handler's own tests pass.
func observabilitySubs(t *testing.T) []string {
	t.Helper()
	file, err := parser.ParseFile(token.NewFileSet(), "observability_handler.go", nil, 0)
	if err != nil {
		t.Fatal(err)
	}
	isSub := func(e ast.Expr) bool {
		ident, ok := e.(*ast.Ident)
		return ok && ident.Name == "sub"
	}
	subs := []string{}
	add := func(e ast.Expr) {
		if lit, ok := e.(*ast.BasicLit); ok && lit.Kind == token.STRING {
			if value, err := strconv.Unquote(lit.Value); err == nil && !slices.Contains(subs, value) {
				subs = append(subs, value)
			}
		}
	}
	ast.Inspect(file, func(n ast.Node) bool {
		switch node := n.(type) {
		case *ast.BinaryExpr:
			if node.Op == token.EQL && isSub(node.X) {
				add(node.Y)
			}
		case *ast.SwitchStmt:
			if node.Tag != nil && isSub(node.Tag) {
				for _, clause := range node.Body.List {
					for _, e := range clause.(*ast.CaseClause).List {
						add(e)
					}
				}
			}
		}
		return true
	})
	if len(subs) < 10 {
		t.Fatalf("found only %v: has the handler changed shape?", subs)
	}
	return subs
}

func TestObservabilityEveryHandledPathIsRouted(t *testing.T) {
	for _, sub := range observabilitySubs(t) {
		if !slices.Contains(ConsoleObservabilityRoutes, consoleObservabilityPath+"/"+sub) {
			t.Errorf("the handler serves %q but ConsoleObservabilityRoutes does not list it", sub)
		}
	}
}

// The web client is not in the API image build, so this one runs only from
// a full checkout.
func TestObservabilityEveryPathTheWebCallsIsRouted(t *testing.T) {
	source, err := os.ReadFile("../../../../../apps/web/src/api/observability.ts")
	if err != nil {
		t.Skip("the web client is not in this build")
	}
	found := regexp.MustCompile(`\$\{BASE\}/([a-z-]+)`).FindAllSubmatch(source, -1)
	if len(found) < 10 {
		t.Fatalf("found only %d paths: has the client changed shape?", len(found))
	}
	for _, match := range found {
		path := consoleObservabilityPath + "/" + string(match[1])
		if !slices.Contains(ConsoleObservabilityRoutes, path) {
			t.Errorf("the web client calls %s but ConsoleObservabilityRoutes does not list it", path)
		}
	}
}
