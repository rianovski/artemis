package httpapi

import (
	"context"

	"artemis-insight/internal/observability/artemis"
)

func (f *fakeAgentControl) SetHostApm(_ context.Context, cluster, target string, choice artemis.HostApmChoice, _ string) (map[string]artemis.HostApmChoice, error) {
	return map[string]artemis.HostApmChoice{target: choice}, nil
}
