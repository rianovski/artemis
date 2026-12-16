package artemis

import (
	"context"
	"errors"
	"strings"
	"testing"

	"artemis-insight/internal/observability/pgtesting"
)

func TestANamespaceLabelWinsOverTheChoiceAndTheRevisionFollowsTheContent(t *testing.T) {
	chosen := map[string]string{"ns-1": "project-a", "ns-2": "project-a", "ns-4": "project-b"}
	labels := map[string]string{"ns-2": "project-c", "ns-9": "project-b", "Bad NS": "x", "ns-8": "bad label!"}
	m := MergeProjectMap(chosen, labels)
	want := map[string]string{"ns-1": "project-a", "ns-2": "project-c", "ns-4": "project-b", "ns-9": "project-b"}
	if len(m.Namespaces) != len(want) {
		t.Fatalf("mapping = %v", m.Namespaces)
	}
	for ns, p := range want {
		if m.Namespaces[ns] != p {
			t.Fatalf("%s = %q, want %q (%v)", ns, m.Namespaces[ns], p, m.Namespaces)
		}
	}
	again := MergeProjectMap(map[string]string{"ns-4": "project-b", "ns-1": "project-a", "ns-2": "project-a"}, labels)
	if m.Revision <= 0 || m.Revision != again.Revision || m.Revision >= 1<<53 {
		t.Fatalf("revision %d then %d", m.Revision, again.Revision)
	}
	if moved := MergeProjectMap(map[string]string{"ns-1": "project-b"}, nil); moved.Revision == m.Revision {
		t.Fatal("a different mapping kept the revision")
	}
	if empty := MergeProjectMap(nil, nil); empty.Revision != 0 || empty.Namespaces == nil {
		t.Fatalf("empty = %+v", empty)
	}
}

func TestAProjectOfSomeNamespacesIsNamedAfterItself(t *testing.T) {
	in, err := ResolveProject(ProjectInput{WorkspaceID: 1, Kind: ProjectAgent, Name: "Demo Shop SIT", Cluster: "demo-shop-dev", Namespaces: []string{"ns-2", "ns-1"}})
	if err != nil || in.Project != "demo-shop-sit" || strings.Join(in.Namespaces, ",") != "ns-1,ns-2" {
		t.Fatalf("%+v %v", in, err)
	}
	whole, err := ResolveProject(ProjectInput{WorkspaceID: 1, Kind: ProjectAgent, Name: "DemoShop", Cluster: "demo-shop-dev"})
	if err != nil || whole.Project != "demo-shop-dev" {
		t.Fatalf("the whole cluster = %+v %v", whole, err)
	}
	if _, err := ResolveProject(ProjectInput{WorkspaceID: 1, Kind: ProjectWeb, Name: "Shop", Namespaces: []string{"ns-1"}}); !errors.Is(err, ErrInvalidRegistry) {
		t.Fatalf("a web project with namespaces = %v", err)
	}
}

func TestProjectNamespacesAreCleaned(t *testing.T) {
	got, err := NormalizeProjectNamespaces([]string{" ns-2", "ns-1", "ns-2", ""})
	if err != nil || strings.Join(got, ",") != "ns-1,ns-2" {
		t.Fatalf("%v %v", got, err)
	}
	if _, err := NormalizeProjectNamespaces([]string{"Not_A_Namespace"}); !errors.Is(err, ErrInvalidRegistry) {
		t.Fatalf("bad name = %v", err)
	}
}

// Two projects of one cluster hold their own namespaces; a namespace cannot
// be in both, and the controller is sent the cluster's mapping.
func TestProjectNamespacesPerCluster(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	ctx := context.Background()
	if _, err := db.ExecContext(ctx, `CREATE SCHEMA IF NOT EXISTS observability; CREATE TABLE IF NOT EXISTS observability.audit_events (
		id BIGSERIAL PRIMARY KEY, domain TEXT, entity_id TEXT, action TEXT, actor TEXT, details TEXT,
		created_at TIMESTAMPTZ DEFAULT NOW())`); err != nil {
		t.Fatal(err)
	}
	store := NewSQLAdapter(db)
	if err := store.ensureWorkspaces(ctx); err != nil {
		t.Fatal(err)
	}
	ws, err := store.CreateWorkspace(ctx, "Namespaces Test", "", "admin")
	if err != nil {
		t.Fatal(err)
	}
	a, err := store.CreateProject(ctx, ProjectInput{WorkspaceID: ws.ID, Kind: ProjectAgent, Name: "Project A", Cluster: "ns-test-cluster", Project: "project-a"}, "admin")
	if err != nil {
		t.Fatal(err)
	}
	b, err := store.CreateProject(ctx, ProjectInput{WorkspaceID: ws.ID, Kind: ProjectAgent, Name: "Project B", Cluster: "ns-test-cluster", Project: "project-b"}, "admin")
	if err != nil {
		t.Fatal(err)
	}
	web, err := store.CreateProject(ctx, ProjectInput{WorkspaceID: ws.ID, Kind: ProjectWeb, Name: "NS Test Web"}, "admin")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := store.SetProjectNamespaces(ctx, a.ID, []string{"ns-1", "ns-2", "ns-3"}, "admin"); err != nil {
		t.Fatal(err)
	}
	// A project made with its namespaces at once: one already in A refuses it
	// whole, and nothing is left behind.
	if _, err := store.CreateProject(ctx, ProjectInput{WorkspaceID: ws.ID, Kind: ProjectAgent, Name: "Project C", Cluster: "ns-test-cluster", Namespaces: []string{"ns-1", "ns-8"}}, "admin"); !errors.Is(err, ErrNamespaceTaken) {
		t.Fatalf("a new project taking A's namespace = %v", err)
	}
	c, err := store.CreateProject(ctx, ProjectInput{WorkspaceID: ws.ID, Kind: ProjectAgent, Name: "Project C", Cluster: "ns-test-cluster", Namespaces: []string{"ns-8"}}, "admin")
	if err != nil || c.Project != "project-c" || strings.Join(c.Namespaces, ",") != "ns-8" {
		t.Fatalf("project C = %+v %v", c, err)
	}
	if _, err := store.SetProjectNamespaces(ctx, b.ID, []string{"ns-3", "ns-4"}, "admin"); !errors.Is(err, ErrNamespaceTaken) || !strings.Contains(err.Error(), "ns-3 is in Project A") {
		t.Fatalf("a namespace of A given to B = %v", err)
	}
	if _, err := store.SetProjectNamespaces(ctx, b.ID, []string{"ns-4", "ns-5", "ns-6"}, "admin"); err != nil {
		t.Fatal(err)
	}
	if _, err := store.SetProjectNamespaces(ctx, web.ID, []string{"ns-7"}, "admin"); !errors.Is(err, ErrInvalidRegistry) {
		t.Fatalf("a web project's namespaces = %v", err)
	}
	chosen, err := store.ChosenProjectNamespaces(ctx, "ns-test-cluster")
	if err != nil || len(chosen) != 7 || chosen["ns-2"] != "project-a" || chosen["ns-5"] != "project-b" || chosen["ns-8"] != "project-c" {
		t.Fatalf("chosen = %v %v", chosen, err)
	}
	registry, err := store.Registry(ctx)
	if err != nil {
		t.Fatal(err)
	}
	for _, w := range registry {
		for _, p := range w.Projects {
			if p.ID == a.ID && strings.Join(p.Namespaces, ",") != "ns-1,ns-2,ns-3" {
				t.Fatalf("registry namespaces of A = %v", p.Namespaces)
			}
		}
	}
	// Emptying A frees its namespaces.
	if _, err := store.SetProjectNamespaces(ctx, a.ID, nil, "admin"); err != nil {
		t.Fatal(err)
	}
	if _, err := store.SetProjectNamespaces(ctx, b.ID, []string{"ns-1", "ns-4"}, "admin"); err != nil {
		t.Fatal(err)
	}
}
