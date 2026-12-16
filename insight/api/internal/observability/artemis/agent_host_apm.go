package artemis

import (
	"context"
	"encoding/json"
	"errors"
	"regexp"
	"sort"
)

// APM on hosts from Manage Observability, as for a cluster's workloads: each
// host reports what it could trace (IIS application pools on Windows Server,
// systemd units and Docker containers with a detected language on a Linux VM) and what is on; the
// administrator turns a target on or off for the whole group, and every host
// of the group that has it follows on its next request (agent 0.19.11+).

// HostApmTarget is one application a host could trace.
type HostApmTarget struct {
	// Kind is "pool" (IIS application pool), "unit" (systemd unit) or
	// "container" (a Docker container, as docker:<project>:<service>; agent
	// 0.20.0, on when Docker next creates it).
	Kind    string `json:"kind"`
	Name    string `json:"name"`
	Lang    string `json:"lang,omitempty"`
	Service string `json:"service,omitempty"`
	On      bool   `json:"on"`
	// Error is why the host could not follow the group's choice.
	Error string `json:"error,omitempty"`
}

// HostApmChoice is the administrator's choice for one target of a group.
type HostApmChoice struct {
	On   bool   `json:"on"`
	Lang string `json:"lang,omitempty"`
}

// ErrInvalidHostApm is a target name or language the agent cannot use.
var ErrInvalidHostApm = errors.New("artemis: invalid host APM target")

var (
	hostApmTargetPattern = regexp.MustCompile(`^[A-Za-z0-9@._: ()-]{1,128}$`)
	hostApmLangs         = map[string]bool{"": true, "java": true, "nodejs": true, "python": true, "dotnet": true}
	hostApmKinds         = map[string]bool{"pool": true, "unit": true, "container": true}
)

const maxHostApmTargets = 1000

func cleanHostApmTargets(in []HostApmTarget) []HostApmTarget {
	out := []HostApmTarget{}
	for _, t := range in {
		if len(out) >= maxHostApmTargets || !hostApmTargetPattern.MatchString(t.Name) || !hostApmKinds[t.Kind] {
			continue
		}
		if !hostApmLangs[t.Lang] {
			t.Lang = ""
		}
		t.Service, t.Error = clip(t.Service, 128), clip(t.Error, 512)
		out = append(out, t)
	}
	return out
}

func decodeHostApmChoices(text string) map[string]HostApmChoice {
	out := map[string]HostApmChoice{}
	if err := json.Unmarshal([]byte(text), &out); err != nil || out == nil {
		return map[string]HostApmChoice{}
	}
	return out
}

// SetHostApm turns one target on or off for every host of a group.
func (a *SQLAdapter) SetHostApm(ctx context.Context, cluster, target string, choice HostApmChoice, by string) (map[string]HostApmChoice, error) {
	if !enrollClusterPattern.MatchString(cluster) {
		return nil, ErrInvalidEnrollCluster
	}
	if !hostApmTargetPattern.MatchString(target) || !hostApmLangs[choice.Lang] {
		return nil, ErrInvalidHostApm
	}
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, err
	}
	defer tx.Rollback()
	var platform, state, current string
	if err := tx.QueryRowContext(ctx, `
		SELECT platform, desired_state, host_apm::text FROM observability.observability_agent_clusters WHERE cluster = $1 FOR UPDATE`, cluster).
		Scan(&platform, &state, &current); err != nil {
		return nil, ErrInvalidEnrollCluster
	}
	if platform != HostPlatform || state == AgentRemoved {
		return nil, ErrInvalidAgentAction
	}
	choices := decodeHostApmChoices(current)
	choices[target] = choice
	if len(choices) > maxHostApmTargets {
		return nil, ErrInvalidHostApm
	}
	encoded, err := json.Marshal(choices)
	if err != nil {
		return nil, err
	}
	if _, err := tx.ExecContext(ctx, `
		UPDATE observability.observability_agent_clusters SET host_apm = $2::jsonb, changed_by = $3, changed_at = NOW()
		WHERE cluster = $1`, cluster, string(encoded), by); err != nil {
		return nil, err
	}
	return choices, tx.Commit()
}

// hostApmChoices is every group's choices.
func (a *SQLAdapter) hostApmChoices(ctx context.Context) (map[string]map[string]HostApmChoice, error) {
	rows, err := a.db.QueryContext(ctx, `
		SELECT cluster, host_apm::text FROM observability.observability_agent_clusters WHERE platform = $1`, HostPlatform)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := map[string]map[string]HostApmChoice{}
	for rows.Next() {
		var cluster, text string
		if err := rows.Scan(&cluster, &text); err != nil {
			return nil, err
		}
		if c := decodeHostApmChoices(text); len(c) > 0 {
			out[cluster] = c
		}
	}
	return out, rows.Err()
}

// hostApmAnswer is a group's choices as the agent reads them, in a stable order.
func hostApmAnswer(choices map[string]HostApmChoice) []HostApmOrder {
	if len(choices) == 0 {
		return nil
	}
	out := make([]HostApmOrder, 0, len(choices))
	for name, c := range choices {
		out = append(out, HostApmOrder{Name: name, On: c.On, Lang: c.Lang})
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Name < out[j].Name })
	return out
}

// HostApmOrder is one target the agent turns on or off.
type HostApmOrder struct {
	Name string `json:"name"`
	On   bool   `json:"on"`
	Lang string `json:"lang,omitempty"`
}
