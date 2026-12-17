package artemis

import (
	"strings"
	"testing"
)

func TestSlugify(t *testing.T) {
	for in, want := range map[string]string{
		"Orders Android":        "orders-android",
		"  Demo / Workshop  ":   "demo-workshop",
		"demo-shop-dev":         "demo-shop-dev",
		"!!!":                   "",
		strings.Repeat("a", 80): strings.Repeat("a", 63),
	} {
		if got := Slugify(in); got != want {
			t.Errorf("Slugify(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestResolveProject(t *testing.T) {
	mobile, err := ResolveProject(ProjectInput{WorkspaceID: 1, Kind: ProjectMobile, Name: " Orders  Android "})
	if err != nil || mobile.Cluster != "mobile" || mobile.Project != "orders-android" || mobile.Name != "Orders Android" {
		t.Fatalf("mobile = %+v %v", mobile, err)
	}
	// An agent project without a project label reports under the cluster's name,
	// as the chart's default does.
	agent, err := ResolveProject(ProjectInput{WorkspaceID: 1, Kind: ProjectAgent, Name: "Demo Shop dev", Cluster: "demo-shop-dev"})
	if err != nil || agent.Cluster != "demo-shop-dev" || agent.Project != "demo-shop-dev" {
		t.Fatalf("agent = %+v %v", agent, err)
	}
	// An Azure application reports as azure/slug and takes no sites.
	az, err := ResolveProject(ProjectInput{WorkspaceID: 1, Kind: ProjectAzure, Name: "Acme Auth Prod"})
	if err != nil || az.Cluster != "azure" || az.Project != "acme-auth-prod" {
		t.Fatalf("azure = %+v %v", az, err)
	}
	if _, err := ResolveProject(ProjectInput{WorkspaceID: 1, Kind: ProjectAzure, Name: "x", Origins: []string{"https://x.example"}}); err == nil {
		t.Error("an Azure application took sites")
	}
	for _, bad := range []ProjectInput{
		{WorkspaceID: 1, Kind: ProjectAgent, Name: "x"},                    // no cluster
		{WorkspaceID: 1, Kind: "database", Name: "x", Cluster: "c"},        // unknown kind
		{WorkspaceID: 0, Kind: ProjectWeb, Name: "x"},                      // no workspace
		{WorkspaceID: 1, Kind: ProjectWeb, Name: "!!!"},                    // nothing to slug
		{WorkspaceID: 1, Kind: ProjectAgent, Name: "x", Cluster: "a b"},    // not a label
		{WorkspaceID: 1, Kind: ProjectWeb, Name: strings.Repeat("n", 121)}, // too long
	} {
		if _, err := ResolveProject(bad); err == nil {
			t.Errorf("accepted %+v", bad)
		}
	}
}

func TestWithRegistryKeepsBothSides(t *testing.T) {
	demo := Workspace{Cluster: "shop-k3s", Project: "shop-platform"}
	app := Workspace{Cluster: "mobile", Project: "orders-android"}
	stray := Workspace{Cluster: "demo-prod", Project: "demo-prod"}
	out := WithRegistry(
		[]WorkspaceSummary{{Workspace: demo, Pods: 4}, {Workspace: stray}},
		[]ProjectRef{
			{Workspace: demo, ProjectID: 1, Kind: ProjectAgent, WorkspaceID: 1, WorkspaceName: "Platform"},
			{Workspace: app, ProjectID: 2, Kind: ProjectMobile, WorkspaceID: 1, WorkspaceName: "Platform"},
		})
	got := map[string]WorkspaceSummary{}
	for _, s := range out {
		got[s.Key()] = s
	}
	if len(out) != 3 {
		t.Fatalf("out = %+v", out)
	}
	if s := got[demo.Key()]; !s.Registered || !s.Reporting || s.Pods != 4 || s.WorkspaceName != "Platform" {
		t.Fatalf("demo = %+v", s)
	}
	if s := got[app.Key()]; !s.Registered || s.Reporting || s.Namespaces == nil {
		t.Fatalf("app = %+v", s)
	}
	if s := got[stray.Key()]; s.Registered || !s.Reporting {
		t.Fatalf("stray = %+v", s)
	}
}

func TestResolveProjectPlatform(t *testing.T) {
	base := ProjectInput{WorkspaceID: 1, Kind: ProjectAgent, Name: "Telephony IIS", Cluster: "telephony-iis"}
	for _, tc := range []struct {
		platform, want string
		namespaces     []string
		ok             bool
	}{
		{"", "", nil, true},
		{"kubernetes", "", nil, true},
		{"windows", "windows", nil, true},
		{"linux", "linux", nil, true},
		{"linux", "", []string{"payments"}, false},
		{"macos", "", nil, false},
	} {
		in := base
		in.Platform, in.Namespaces = tc.platform, tc.namespaces
		got, err := ResolveProject(in)
		if (err == nil) != tc.ok {
			t.Fatalf("%q %v: err %v, want ok=%v", tc.platform, tc.namespaces, err, tc.ok)
		}
		if tc.ok && got.Platform != tc.want {
			t.Fatalf("%q: platform %q, want %q", tc.platform, got.Platform, tc.want)
		}
	}
	if _, err := ResolveProject(ProjectInput{WorkspaceID: 1, Kind: ProjectWeb, Name: "Shop", Platform: "windows"}); err == nil {
		t.Fatal("a web project took a platform")
	}
}

func TestHostGroupPlatform(t *testing.T) {
	hosts := func(os ...string) []AgentHost {
		out := []AgentHost{}
		for _, o := range os {
			out = append(out, AgentHost{OS: o})
		}
		return out
	}
	for _, tc := range []struct {
		c    AgentCluster
		want string
	}{
		{AgentCluster{Platform: "kubernetes"}, ""},
		{AgentCluster{Platform: "hosts"}, "hosts"},
		{AgentCluster{Platform: "hosts", Hosts: hosts("windows", "windows")}, "windows"},
		{AgentCluster{Platform: "hosts", Hosts: hosts("linux")}, "linux"},
		{AgentCluster{Platform: "hosts", Hosts: hosts("linux", "windows")}, "hosts"},
	} {
		if got := HostGroupPlatform(tc.c); got != tc.want {
			t.Fatalf("%+v: %q, want %q", tc.c, got, tc.want)
		}
	}
}
