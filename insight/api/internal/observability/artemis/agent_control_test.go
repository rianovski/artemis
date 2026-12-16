package artemis

import (
	"context"
	"testing"
)

func TestAgentVersionsOrder(t *testing.T) {
	cases := []struct {
		a, b  string
		newer bool
	}{
		{"v0.1.0-shadow.105", "v0.1.0-shadow.104", true},
		{"v0.1.0-shadow.104", "v0.1.0-shadow.105", false},
		{"v0.1.0-shadow.104", "v0.1.0-shadow.104", false},
		{"v0.1.0", "v0.1.0-shadow.999", true},
		{"v0.2.0-shadow.1", "v0.1.0", true},
		{"v0.10.0", "v0.9.9", true},
		{"latest", "v0.1.0", false},
		{"v0.1.0", "latest", false},
	}
	for _, c := range cases {
		if got := NewerVersion(c.a, c.b); got != c.newer {
			t.Errorf("NewerVersion(%q, %q) = %v", c.a, c.b, got)
		}
	}
}

func TestOnlyReleasesAreOffered(t *testing.T) {
	for version, release := range map[string]bool{"v0.13.0": true, "v0.13.0-shadow.2": false, "latest": false, "0.13.0": false} {
		if IsAgentRelease(version) != release {
			t.Errorf("IsAgentRelease(%q) = %v", version, !release)
		}
	}
}

func TestImageVersionAndRepository(t *testing.T) {
	image := "registry.example.com:443/artemis/artemis-sensor:v0.1.0-shadow.104@sha256:3455"
	if got := ImageVersion(image); got != "v0.1.0-shadow.104" {
		t.Errorf("version %q", got)
	}
	if got := imageRepository(image); got != "registry.example.com:443/artemis/artemis-sensor" {
		t.Errorf("repository %q", got)
	}
	if got := ImageVersion("registry.example.com:443/artemis/artemis-sensor"); got != "" {
		t.Errorf("an untagged image has version %q", got)
	}
}

type fixedReleases struct{ release AgentRelease }

func (f fixedReleases) Latest(context.Context) (AgentRelease, error) { return f.release, nil }

func TestUpdateImageOnlyMovesForward(t *testing.T) {
	const repo = "registry.example.com/artemis/artemis-sensor"
	running := repo + ":v0.1.0-shadow.104@sha256:aa"
	newer := AgentRelease{Version: "v0.1.0-shadow.105", Image: repo + ":v0.1.0-shadow.105@sha256:bb"}
	e := (&Enrollment{}).WithReleases(fixedReleases{newer})
	ctx := context.Background()

	if got := e.updateImage(ctx, AgentCluster{AutoUpdate: true}, running); got != newer.Image {
		t.Errorf("auto update: %q", got)
	}
	if got := e.updateImage(ctx, AgentCluster{AutoUpdate: false}, running); got != "" {
		t.Errorf("manual cluster moved by itself: %q", got)
	}
	if got := e.updateImage(ctx, AgentCluster{UpdateTo: newer.Image}, running); got != newer.Image {
		t.Errorf("update now: %q", got)
	}
	if got := e.updateImage(ctx, AgentCluster{AutoUpdate: true}, repo+":v0.1.0-shadow.106"); got != "" {
		t.Errorf("downgrade: %q", got)
	}
	if got := e.updateImage(ctx, AgentCluster{AutoUpdate: true}, "elsewhere.example/agent:v0.1.0-shadow.1"); got != "" {
		t.Errorf("another repository: %q", got)
	}
	if got := e.updateImage(ctx, AgentCluster{AutoUpdate: true}, ""); got != "" {
		t.Errorf("unknown running image: %q", got)
	}
	pinned := AgentCluster{AutoUpdate: true, UpdateTo: repo + ":v0.1.0-shadow.107"}
	if got := e.updateImage(ctx, pinned, running); got != pinned.UpdateTo {
		t.Errorf("a newer pinned update lost to an older release: %q", got)
	}
}
