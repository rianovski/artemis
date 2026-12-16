package artemis

import (
	"context"
	"errors"
	"strings"
	"testing"
)

func TestNormalizeNamespacePolicy(t *testing.T) {
	mode, names, err := NormalizeNamespacePolicy("include", []string{" shop ", "api", "shop", ""})
	if err != nil || mode != NamespacesInclude || strings.Join(names, ",") != "api,shop" {
		t.Errorf("include: %q %v %v", mode, names, err)
	}
	if mode, names, err := NormalizeNamespacePolicy("all", []string{"shop"}); err != nil || mode != NamespacesAll || len(names) != 0 {
		t.Errorf("all keeps no names: %q %v %v", mode, names, err)
	}
	if mode, _, err := NormalizeNamespacePolicy("exclude", nil); err != nil || mode != NamespacesAll {
		t.Errorf("exclude nothing is all: %q %v", mode, err)
	}
	for _, c := range []struct {
		mode  string
		names []string
	}{
		{"include", nil},
		{"only", []string{"shop"}},
		{"exclude", []string{"Shop"}},
		{"exclude", []string{"-shop"}},
		{"exclude", []string{strings.Repeat("a", 64)}},
		{"exclude", []string{"shop;drop"}},
	} {
		if _, _, err := NormalizeNamespacePolicy(c.mode, c.names); !errors.Is(err, ErrInvalidNamespacePolicy) {
			t.Errorf("%q %v accepted", c.mode, c.names)
		}
	}
}

func TestCleanReportedNamespaces(t *testing.T) {
	got := cleanReportedNamespaces([]ReportedNamespace{{Name: "shop", Pods: 2}, {Name: "api", Pods: -1}, {Name: "shop", Pods: 9}, {Name: "No"}})
	if len(got) != 2 || got[0].Name != "api" || got[0].Pods != 0 || got[1].Pods != 2 {
		t.Errorf("cleaned: %+v", got)
	}
}

func TestClusterNamespacesComeFromTheClusterAgent(t *testing.T) {
	q := &fakeQuerier{instant: []rule{{contains: "artemis_cluster_namespace_pods", samples: []Sample{
		{Labels: map[string]string{"cluster": "shop-prod", "namespace": "shop", "system": "false"}, Value: 4},
		{Labels: map[string]string{"cluster": "shop-prod", "namespace": "kube-system", "system": "true"}, Value: 9},
		{Labels: map[string]string{"cluster": "other", "namespace": "api", "system": "false"}, Value: 1},
		{Labels: map[string]string{"namespace": "lost"}, Value: 1},
	}}}}
	got, err := NewService(q).ClusterNamespaces(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	shop := got["shop-prod"]
	if len(got) != 2 || len(shop) != 2 || shop[0].Name != "kube-system" || !shop[0].System || shop[1].Pods != 4 {
		t.Errorf("namespaces: %+v", got)
	}
}
