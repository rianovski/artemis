package httpapi

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// fakeObservabilityRegistry is grants plus registered projects, as the real
// artemis.SQLAdapter is both.
type fakeObservabilityRegistry struct {
	fakeObservabilityGrants
	projects []artemis.ProjectRef
	created  []string
}

func (f *fakeObservabilityRegistry) Projects(context.Context) ([]artemis.ProjectRef, error) {
	return f.projects, nil
}

func (f *fakeObservabilityRegistry) Registry(context.Context) ([]artemis.RegisteredWorkspace, error) {
	byID := map[int64]*artemis.RegisteredWorkspace{}
	out := []artemis.RegisteredWorkspace{}
	for _, p := range f.projects {
		if byID[p.WorkspaceID] == nil {
			out = append(out, artemis.RegisteredWorkspace{ID: p.WorkspaceID, Slug: p.WorkspaceSlug, Name: p.WorkspaceName})
			byID[p.WorkspaceID] = &out[len(out)-1]
		}
		ws := byID[p.WorkspaceID]
		ws.Projects = append(ws.Projects, artemis.Project{ID: p.ProjectID, WorkspaceID: p.WorkspaceID, Kind: p.Kind, Name: p.ProjectName, Cluster: p.Cluster, Project: p.Project})
	}
	return out, nil
}

func (f *fakeObservabilityRegistry) CreateWorkspace(_ context.Context, name, slug, actor string) (artemis.RegisteredWorkspace, error) {
	f.created = append(f.created, "workspace "+name+" "+actor)
	return artemis.RegisteredWorkspace{ID: 99, Name: name, Slug: slug}, nil
}

func (f *fakeObservabilityRegistry) RenameWorkspace(context.Context, int64, string, string) error {
	return nil
}

func (f *fakeObservabilityRegistry) DeleteWorkspace(_ context.Context, id int64, _ string) error {
	if id == 1 {
		return artemis.ErrRegistryConflict
	}
	return artemis.ErrRegistryNotFound
}

func (f *fakeObservabilityRegistry) CreateProject(_ context.Context, in artemis.ProjectInput, actor string) (artemis.Project, error) {
	in, err := artemis.ResolveProject(in)
	if err != nil {
		return artemis.Project{}, err
	}
	f.created = append(f.created, "project "+in.Cluster+"/"+in.Project+" "+actor)
	f.projects = append(f.projects, artemis.ProjectRef{Workspace: artemis.Workspace{Cluster: in.Cluster, Project: in.Project}, ProjectID: int64(100 + len(f.created)), ProjectName: in.Name, Kind: in.Kind, WorkspaceID: in.WorkspaceID})
	return artemis.Project{Kind: in.Kind, Name: in.Name, Cluster: in.Cluster, Project: in.Project}, nil
}

func (f *fakeObservabilityRegistry) UpdateProject(context.Context, int64, int64, string, string) error {
	return nil
}

func (f *fakeObservabilityRegistry) DeleteProject(context.Context, int64, string) error { return nil }

func (f *fakeObservabilityRegistry) SplitApp(_ context.Context, clusterID int64, appKind, name, actor string) (artemis.Project, error) {
	if clusterID != 1 || name == "" || appKind != artemis.ProjectWeb {
		return artemis.Project{}, artemis.ErrInvalidRegistry
	}
	f.created = append(f.created, "split 1 as "+name+" "+actor)
	return artemis.Project{}, nil
}

func (f *fakeObservabilityRegistry) MergeAppProject(_ context.Context, sourceID, targetID int64, actor string) error {
	if sourceID != 2 || targetID != 1 {
		return artemis.ErrInvalidRegistry
	}
	f.created = append(f.created, "merge 2 into 1 "+actor)
	return nil
}

func (f *fakeObservabilityRegistry) SetWorkspaceTeam(context.Context, int64, string, bool, string) error {
	return nil
}

func (f *fakeObservabilityRegistry) CreateAppKey(_ context.Context, projectID int64, _ string, grace time.Duration, _ string) (string, artemis.AppKey, error) {
	if projectID != 2 {
		return "", artemis.AppKey{}, artemis.ErrInvalidRegistry
	}
	f.created = append(f.created, "key "+grace.String())
	return "aem_secret-value", artemis.AppKey{ID: 1, ProjectID: projectID, Hint: "aem_secr"}, nil
}

func (f *fakeObservabilityRegistry) RevokeAppKey(context.Context, int64, string) error { return nil }

func (f *fakeObservabilityRegistry) SetProjectOrigins(_ context.Context, _ int64, origins []string, _ string) error {
	_, err := artemis.CleanOrigins(origins)
	if err != nil {
		return artemis.ErrInvalidRegistry
	}
	return nil
}

func (f *fakeObservabilityRegistry) SetProjectNamespaces(_ context.Context, id int64, names []string, _ string) (artemis.Project, error) {
	names, err := artemis.NormalizeProjectNamespaces(names)
	if err != nil {
		return artemis.Project{}, err
	}
	for _, ns := range names {
		if ns == "taken" {
			return artemis.Project{}, fmt.Errorf("%w: taken is in Project B", artemis.ErrNamespaceTaken)
		}
	}
	return artemis.Project{ID: id, Namespaces: names}, nil
}

func (f *fakeObservabilityRegistry) SetMobileSettings(_ context.Context, id int64, in artemis.MobileSettings, actor string) error {
	if _, err := artemis.CleanMobileSettings(artemis.ProjectMobile, in); err != nil {
		return err
	}
	f.created = append(f.created, fmt.Sprintf("settings %d %d %s", id, len(in.Journeys), actor))
	return nil
}

func (f *fakeObservabilityRegistry) HubAppsStatus(context.Context) (artemis.HubAppsState, error) {
	return artemis.HubAppsState{Revision: "abc", AppliedRevision: "abc"}, nil
}

var obsMobile = artemis.Workspace{Cluster: "mobile", Project: "orders-android"}

func registryHandler(metrics *fakeObservabilityMetrics, registry *fakeObservabilityRegistry, s obsSession) http.Handler {
	callers := func(*http.Request) Caller {
		return Caller{Authenticated: true, Role: s.role, Username: "tester", Observability: s.permission, Teams: teamList(s.teams)}
	}
	return NewConsoleObservabilityHandler(metrics, registry, callers)
}

func demoShopRegistry() *fakeObservabilityRegistry {
	return &fakeObservabilityRegistry{
		fakeObservabilityGrants: fakeObservabilityGrants{allowed: map[string]map[string]bool{
			"demo-shop": {obsDemo.Key(): true, obsMobile.Key(): true},
		}},
		projects: []artemis.ProjectRef{
			{Workspace: obsDemo, ProjectID: 1, ProjectName: "platform", Kind: artemis.ProjectAgent, WorkspaceID: 1, WorkspaceSlug: "demo-shop", WorkspaceName: "Demo Shop"},
			{Workspace: obsMobile, ProjectID: 2, ProjectName: "Orders Android", Kind: artemis.ProjectMobile, WorkspaceID: 1, WorkspaceSlug: "demo-shop", WorkspaceName: "Demo Shop"},
		},
	}
}

// A project exists before it sends anything: the granted team sees it and its
// pages answer (empty), which is the point of registering it.
func TestObservabilityRegisteredProjectOpensBeforeItReports(t *testing.T) {
	metrics := discovered() // reports obsDemo and obsOther, never the mobile app
	h := registryHandler(metrics, demoShopRegistry(), obsSession{role: "staff", permission: true, teams: "demo-shop"})
	_, body := obsGet(t, h, consoleObservabilityPath+"/workspaces")
	list := body["workspaces"].([]any)
	if len(list) != 2 {
		t.Fatalf("workspaces = %v", list)
	}
	byProject := map[string]map[string]any{}
	for _, item := range list {
		row := item.(map[string]any)
		byProject[row["project"].(string)] = row
	}
	mobile := byProject["orders-android"]
	if mobile == nil || mobile["registered"] != true || mobile["reporting"] != false || mobile["workspace_name"] != "Demo Shop" || mobile["kind"] != "mobile" {
		t.Fatalf("mobile project = %v", mobile)
	}
	if demo := byProject["lab-platform"]; demo["reporting"] != true || demo["registered"] != true {
		t.Fatalf("agent project = %v", demo)
	}
	if response, _ := obsGet(t, h, consoleObservabilityPath+"/mobile?cluster=mobile&project=orders-android&range=1h"); response.Code != http.StatusOK {
		t.Fatalf("a registered project's page answered %d", response.Code)
	}
	if response, _ := obsGet(t, h, consoleObservabilityPath+"/overview?cluster=demo-prod&project=demo-prod&range=1h"); response.Code != http.StatusNotFound {
		t.Fatalf("an ungranted pair answered %d", response.Code)
	}
}

// A reporting pair no project holds is for administrators only, as an
// ungranted workspace is today.
func TestObservabilityUnassignedPairsAreForAdministrators(t *testing.T) {
	registry := demoShopRegistry()
	registry.allowed["network"] = map[string]bool{obsOther.Key(): true} // a stale grant on an unregistered pair
	staff := registryHandler(discovered(), registry, obsSession{role: "staff", permission: true, teams: "network"})
	_, body := obsGet(t, staff, consoleObservabilityPath+"/workspaces")
	if list := body["workspaces"].([]any); len(list) != 1 {
		t.Fatalf("staff workspaces = %v", list)
	}
	admin := registryHandler(discovered(), registry, obsSession{role: "admin"})
	_, body = obsGet(t, admin, consoleObservabilityPath+"/workspaces")
	if list := body["workspaces"].([]any); len(list) != 3 {
		t.Fatalf("admin workspaces = %v", list)
	}
	_, body = obsGet(t, admin, consoleObservabilityPath+"/registry")
	unassigned := body["unassigned"].([]any)
	if len(unassigned) != 1 || unassigned[0].(map[string]any)["cluster"] != "demo-prod" {
		t.Fatalf("unassigned = %v", unassigned)
	}
	if ws := body["workspaces"].([]any); len(ws) != 1 || len(ws[0].(map[string]any)["projects"].([]any)) != 2 {
		t.Fatalf("registry = %v", body["workspaces"])
	}
}

func TestObservabilityRegistryIsAdministratorOnly(t *testing.T) {
	h := registryHandler(discovered(), demoShopRegistry(), obsSession{role: "leader", permission: true, teams: "demo-shop"})
	for _, target := range []string{"/registry", "/registry-workspace", "/registry-project", "/registry-team"} {
		if response, _ := obsGet(t, h, consoleObservabilityPath+target); response.Code != http.StatusForbidden {
			t.Fatalf("%s answered %d to a leader", target, response.Code)
		}
	}
}

func TestObservabilityRegistryWrites(t *testing.T) {
	registry := demoShopRegistry()
	h := registryHandler(discovered(), registry, obsSession{role: "admin"})
	send := func(method, target, body string) int {
		response := httptest.NewRecorder()
		h.ServeHTTP(response, httptest.NewRequest(method, consoleObservabilityPath+target, strings.NewReader(body)))
		return response.Code
	}
	if code := send(http.MethodPost, "/registry-workspace", `{"name":"Acme Pay"}`); code != http.StatusOK {
		t.Fatalf("create workspace = %d", code)
	}
	if code := send(http.MethodPost, "/registry-project", `{"workspace_id":1,"kind":"web","name":"Orders Web"}`); code != http.StatusOK {
		t.Fatalf("create project = %d", code)
	}
	if code := send(http.MethodPost, "/registry-project-merge", `{"id":2,"into":1}`); code != http.StatusOK {
		t.Fatalf("merge = %d", code)
	}
	if code := send(http.MethodPost, "/registry-project-merge", `{"id":1,"into":2}`); code != http.StatusBadRequest {
		t.Fatalf("merge a cluster into a web project = %d", code)
	}
	if code := send(http.MethodPost, "/registry-project-split", `{"id":1,"name":"Orders Web"}`); code != http.StatusOK {
		t.Fatalf("split = %d", code)
	}
	if code := send(http.MethodPost, "/registry-project-split", `{"id":2,"name":"x"}`); code != http.StatusBadRequest {
		t.Fatalf("split a web project = %d", code)
	}
	if code := send(http.MethodGet, "/registry-project-merge", ``); code != http.StatusMethodNotAllowed {
		t.Fatalf("merge by GET = %d", code)
	}
	if code := send(http.MethodPost, "/registry-project", `{"workspace_id":1,"kind":"database","name":"x"}`); code != http.StatusBadRequest {
		t.Fatalf("unknown kind = %d", code)
	}
	if code := send(http.MethodPut, "/registry-mobile-settings", `{"id":2,"settings":{"journeys":[{"key":"checkout","name":"Checkout","steps":[{"name":"Pay","operations":["SubmitPayment"]}]}]}}`); code != http.StatusOK {
		t.Fatalf("mobile settings = %d", code)
	}
	if code := send(http.MethodPut, "/registry-mobile-settings", `{"id":2,"settings":{"config":{"endpoints":["http://plain.example.com"]}}}`); code != http.StatusBadRequest {
		t.Fatalf("plain http endpoint = %d", code)
	}
	if code := send(http.MethodPost, "/registry-project", `{"workspace_id":1,"kind":"agent","name":"x","cluster":"Bad Cluster!"}`); code != http.StatusBadRequest {
		t.Fatalf("bad cluster = %d", code)
	}
	if code := send(http.MethodDelete, "/registry-workspace?id=1", ""); code != http.StatusConflict {
		t.Fatalf("delete non-empty = %d", code)
	}
	if code := send(http.MethodDelete, "/registry-workspace?id=7", ""); code != http.StatusNotFound {
		t.Fatalf("delete missing = %d", code)
	}
	if code := send(http.MethodPut, "/registry-project-namespaces", `{"id":1,"namespaces":["ns-1","ns-2"]}`); code != http.StatusOK {
		t.Fatalf("project namespaces = %d", code)
	}
	if code := send(http.MethodPut, "/registry-project-namespaces", `{"id":1,"namespaces":["Not A Namespace"]}`); code != http.StatusBadRequest {
		t.Fatalf("bad namespace = %d", code)
	}
	taken := httptest.NewRecorder()
	h.ServeHTTP(taken, httptest.NewRequest(http.MethodPut, consoleObservabilityPath+"/registry-project-namespaces", strings.NewReader(`{"id":1,"namespaces":["taken"]}`)))
	if taken.Code != http.StatusConflict || !strings.Contains(taken.Body.String(), "taken is in Project B") {
		t.Fatalf("taken namespace = %d %s", taken.Code, taken.Body.String())
	}
	if code := send(http.MethodPatch, "/registry-team", `{}`); code != http.StatusMethodNotAllowed {
		t.Fatalf("patch = %d", code)
	}
	want := []string{"workspace Acme Pay tester", "project web/orders-web tester", "merge 2 into 1 tester", "split 1 as Orders Web tester", "settings 2 1 tester"}
	if strings.Join(registry.created, "|") != strings.Join(want, "|") {
		t.Fatalf("created = %v", registry.created)
	}
	// Every write answers the registry, so the page needs no second read.
	response := httptest.NewRecorder()
	h.ServeHTTP(response, httptest.NewRequest(http.MethodPut, consoleObservabilityPath+"/registry-team", strings.NewReader(`{"workspace_id":1,"team_id":"network","allowed":true}`)))
	var body map[string]any
	if err := json.Unmarshal(response.Body.Bytes(), &body); err != nil || body["workspaces"] == nil {
		t.Fatalf("team answer = %d %s", response.Code, response.Body.String())
	}
}

// A key is answered once, with no-store, and never again by the registry.
func TestObservabilityAppKeyIsShownOnce(t *testing.T) {
	registry := demoShopRegistry()
	h := registryHandler(discovered(), registry, obsSession{role: "admin"})
	response := httptest.NewRecorder()
	h.ServeHTTP(response, httptest.NewRequest(http.MethodPost, consoleObservabilityPath+"/registry-app-key", strings.NewReader(`{"project_id":2,"grace_hours":0}`)))
	var body map[string]any
	_ = json.Unmarshal(response.Body.Bytes(), &body)
	if response.Code != http.StatusOK || body["key"] != "aem_secret-value" || response.Header().Get("Cache-Control") != "no-store" || body["hub_apps"] == nil {
		t.Fatalf("create key = %d %v %v", response.Code, body, response.Header())
	}
	if registry.created[len(registry.created)-1] != "key 0s" {
		t.Fatalf("grace = %v", registry.created)
	}
	if _, again := obsGet(t, h, consoleObservabilityPath+"/registry"); again["key"] != nil {
		t.Fatalf("the registry repeated the key: %v", again)
	}
	response = httptest.NewRecorder()
	h.ServeHTTP(response, httptest.NewRequest(http.MethodPost, consoleObservabilityPath+"/registry-app-key", strings.NewReader(`{"project_id":1}`)))
	if response.Code != http.StatusBadRequest {
		t.Fatalf("a key for an agent project = %d", response.Code)
	}
	response = httptest.NewRecorder()
	h.ServeHTTP(response, httptest.NewRequest(http.MethodPut, consoleObservabilityPath+"/registry-origins", strings.NewReader(`{"id":3,"origins":["http://evil.example.com"]}`)))
	if response.Code != http.StatusBadRequest {
		t.Fatalf("an http origin = %d", response.Code)
	}
}
