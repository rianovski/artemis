package artemis

import (
	"context"
	"fmt"
	"regexp"
	"slices"
	"strings"
	"time"
)

// Detection rules over Azure's activity log (source "azure", rules SC-…). A
// signal is about an Azure resource some workspace checked under Integrations
// › Azure, or the resource group or subscription around it.

const (
	// siemAzureSource is the source id of the activity log, siemSignInSource
	// that of Entra ID's sign-in log.
	siemAzureSource  = "azure"
	siemSignInSource = "azure_signins"
	// siemSignInTarget names what a sign-in signal is about: signing in is to
	// all of Azure, not to one resource.
	siemSignInTarget = "Azure sign-in"
	// siemSignInFailures: an account that got in after this many refusals.
	siemSignInFailures = 5
)

func siemReadsAzure(source string) bool {
	return source == siemAzureSource || source == siemSignInSource
}

// siemSignInReader is Entra ID's sign-in log, where a workspace holds one.
type siemSignInReader interface {
	SignInsReady(ctx context.Context) (bool, error)
	SignIns(ctx context.Context, start, end time.Time) ([]AzureSignIn, error)
}

// siemAzureReader is the activity log and who checked what.
type siemAzureReader interface {
	ActivityLog(ctx context.Context, subscription string, start, end time.Time) ([]AzureActivity, error)
}

// siemAzureTarget is a checked resource and one project of its workspace.
type siemAzureTarget struct {
	project ProjectRef
	item    AzureCatalogItem
}

// siemAzureNamespace stands where a workload's namespace does, so only the
// project whose workspace checked the resource sees its signals. A Kubernetes
// namespace has no dot.
func siemAzureNamespace(project string) string { return "azure." + project }

// SiemNamespaces are the namespaces a workspace reads signals of: its own and
// the one its Azure resources stand in.
func SiemNamespaces(w Workspace, namespaces []string) []string {
	return append(append(make([]string, 0, len(namespaces)+1), namespaces...), siemAzureNamespace(w.Project))
}

// azureRoles are the roles that let their holder change or take everything.
var azureRoles = map[string]string{
	"8e3af657-a8ff-443c-a75c-2fe8c4bcb635": "Owner",
	"b24988ac-6180-42a0-ab88-20f7382dd24c": "Contributor",
	"18d7d88d-d35e-4fb5-a5c3-7773c20a72d9": "User Access Administrator",
	"f58310d9-a9f6-439a-9e8d-f62e7b41a168": "Role Based Access Control Administrator",
}

// azureActions are the operations a rule looks for.
var azureActions = map[string]*regexp.Regexp{
	"SC-001": regexp.MustCompile(`^microsoft\.authorization/roleassignments/write$`),
	"SC-002": regexp.MustCompile(`^microsoft\.compute/virtualmachine(?:s|scalesets/virtualmachines)/(?:runcommand/action|runcommands/write)$`),
	"SC-003": regexp.MustCompile(`^microsoft\.(?:web/sites(?:/slots)?/(?:publishxml/action|config/list/action)|storage/storageaccounts/listkeys/action|(?:cache/redis|documentdb/databaseaccounts)/listkeys/action|(?:servicebus|eventhub)/namespaces/(?:.+/)?authorizationrules/listkeys/action)$`),
	"SC-004": regexp.MustCompile(`^microsoft\.(?:sql/servers|dbforpostgresql/(?:flexible)?servers|dbformysql/(?:flexible)?servers|dbformariadb/servers)/firewallrules/write$`),
	"SC-005": regexp.MustCompile(`^microsoft\.(?:insights/(?:diagnosticsettings|activitylogalerts)|operationalinsights/workspaces|network/networkwatchers/flowlogs)/delete$`),
}

// azureSays is what a rule tells about an operation; "" when it does not
// concern the rule.
func azureSays(rule string, a AzureActivity) string {
	if !azureActions[rule].MatchString(a.Action) {
		return ""
	}
	switch rule {
	case "SC-001":
		if len(a.Detail.Roles) == 0 {
			return "role=unknown"
		}
		for _, id := range a.Detail.Roles {
			if name := azureRoles[id]; name != "" {
				return "role=" + quote(name)
			}
		}
		return ""
	case "SC-004":
		// 0.0.0.0 to 0.0.0.0 is Azure's switch for its own services.
		if a.Detail.From != "" && a.Detail.To != "" {
			return "from=" + a.Detail.From + " to=" + a.Detail.To
		}
	}
	return "status=succeeded"
}

// activities reads a subscription once per window and pass.
func (e *siemEngine) activities(ctx context.Context, subscription string, start, end time.Time) ([]AzureActivity, error) {
	key := subscription + "|" + start.Format(time.RFC3339Nano) + "|" + end.Format(time.RFC3339Nano)
	if known, ok := e.azureReads[key]; ok {
		return known, nil
	}
	rctx, cancel := context.WithTimeout(ctx, 2*siemReadTimeout)
	defer cancel()
	list, err := e.azure.ActivityLog(rctx, subscription, start, end)
	if err != nil {
		return nil, fmt.Errorf("azure activity log: %w", err)
	}
	// Only what some rule looks for is worth keeping.
	kept := []AzureActivity{}
	for _, a := range list {
		for _, action := range azureActions {
			if action.MatchString(a.Action) {
				kept = append(kept, a)
				break
			}
		}
	}
	if e.azureReads == nil {
		e.azureReads = map[string][]AzureActivity{}
	}
	e.azureReads[key] = kept
	return kept, nil
}

func (t siemAzureTarget) target(name string) siemTarget {
	return siemTarget{Cluster: t.project.Cluster, Project: t.project.Project, Namespace: siemAzureNamespace(t.project.Project), Workload: name}
}

// azureValues are the rule's operations in (start, end], one per project,
// thing touched and caller; the value is the caller.
func (e *siemEngine) azureValues(ctx context.Context, r *SiemDetectionRule, start, end time.Time) ([]siemValue, error) {
	bySubscription := map[string][]siemAzureTarget{}
	order := []string{}
	for _, t := range e.azureTargets {
		sub := strings.ToLower(t.item.SubscriptionID)
		if _, ok := bySubscription[sub]; !ok {
			order = append(order, sub)
		}
		bySubscription[sub] = append(bySubscription[sub], t)
	}
	out, index := []siemValue{}, map[string]int{}
	for _, sub := range order {
		if sub == "" || e.azure == nil {
			continue
		}
		list, err := e.activities(ctx, sub, start, end)
		if err != nil {
			return nil, err
		}
		for _, a := range list {
			says := azureSays(r.ID, a)
			if says == "" {
				continue
			}
			scope := azureActedOn(a.Resource)
			caller := a.Caller
			if !azureCaller.MatchString(caller) {
				caller = "unknown"
			}
			line := "event=azure op=" + a.Action + " user=" + caller
			if a.IP != "" {
				line += " ip=" + a.IP
			}
			line += " " + says + " resource=" + scope
			told := map[string]bool{}
			for _, t := range bySubscription[sub] {
				name, ok := azureTouches(scope, t.item)
				if !ok || !ValidLabel(name) || !ValidLabel(t.project.Cluster) || !ValidLabel(t.project.Project) {
					continue
				}
				target := t.target(name)
				key := target.scopeKey() + "\x00" + caller
				// One operation around several checked resources is one.
				if told[key] {
					continue
				}
				told[key] = true
				if i, ok := index[key]; ok {
					out[i].count++
					continue
				}
				index[key] = len(out)
				out = append(out, siemValue{target: target, scope: target.scopeKey(), value: caller, count: 1,
					line: siemLine{LogEntry: LogEntry{Time: a.At, Line: line}}})
			}
		}
	}
	return out, nil
}

// signInSays is what a rule tells about a sign-in; "" when it does not
// concern the rule.
func signInSays(rule string, s AzureSignIn) string {
	switch {
	case rule == "SC-006" && s.Failures >= siemSignInFailures:
		return fmt.Sprintf("failures=%d", s.Failures)
	case rule == "SC-007" && azureCountry.MatchString(s.Country):
		return "status=succeeded"
	case rule == "SC-008" && (s.Risk == "medium" || s.Risk == "high"):
		return "risk=" + s.Risk
	case rule == "SC-009" && s.DeviceCode:
		return "flow=device_code"
	}
	return ""
}

var azureCountry = regexp.MustCompile(`^[A-Z]{2}$`)

// signInTargets are the projects with a checked resource: each is told about
// sign-ins to the Azure its resources stand in.
func (e *siemEngine) signInTargets() []siemTarget {
	out := []siemTarget{}
	for _, t := range e.azureTargets {
		target := t.target(siemSignInTarget)
		if ValidLabel(target.Cluster) && ValidLabel(target.Project) && !slices.Contains(out, target) {
			out = append(out, target)
		}
	}
	return out
}

// signInValues are the rule's sign-ins in (start, end], one per project and
// account, or per country for the rule about new ones.
func (e *siemEngine) signInValues(ctx context.Context, r *SiemDetectionRule, start, end time.Time) ([]siemValue, error) {
	if e.signIns == nil {
		return nil, nil
	}
	key := start.Format(time.RFC3339Nano) + "|" + end.Format(time.RFC3339Nano)
	list, ok := e.signInReads[key]
	if !ok {
		var err error
		rctx, cancel := context.WithTimeout(ctx, 2*siemReadTimeout)
		list, err = e.signIns.SignIns(rctx, start, end)
		cancel()
		if err != nil {
			return nil, fmt.Errorf("azure sign-ins: %w", err)
		}
		if e.signInReads == nil {
			e.signInReads = map[string][]AzureSignIn{}
		}
		e.signInReads[key] = list
	}
	targets := e.signInTargets()
	out, index := []siemValue{}, map[string]int{}
	for _, s := range list {
		says := signInSays(r.ID, s)
		if says == "" {
			continue
		}
		account := strings.ReplaceAll(s.Account, " ", "-")
		if !azureCaller.MatchString(account) {
			account = "unknown"
		}
		line := "event=azure_signin user=" + account
		if s.App {
			line += " kind=application"
		}
		if s.IP != "" {
			line += " ip=" + s.IP
		}
		if azureCountry.MatchString(s.Country) {
			line += " country=" + s.Country
		}
		value := account
		if r.valueIs == valueCountry {
			value = s.Country
		}
		for _, target := range targets {
			key := target.scopeKey() + "\x00" + value
			if i, ok := index[key]; ok {
				out[i].count += float64(s.Count)
				continue
			}
			index[key] = len(out)
			out = append(out, siemValue{target: target, scope: target.scopeKey(), value: value, count: float64(s.Count),
				line: siemLine{LogEntry: LogEntry{Time: s.At, Line: line + " " + says}}})
		}
	}
	return out, nil
}

// azureHits: every operation the rule looks for is worth a signal.
func (e *siemEngine) azureHits(ctx context.Context, r *SiemDetectionRule, win siemWindow) ([]siemHit, error) {
	read := e.azureValues
	if r.Source == siemSignInSource {
		read = e.signInValues
	}
	values, err := read(ctx, r, win.Start, win.End)
	if err != nil {
		return nil, err
	}
	hits := []siemHit{}
	for _, v := range values {
		h := v.target.hit(r, win.End)
		h.withLine(v.line)
		h.Count, h.Users = v.count, []string{v.value}
		hits = append(hits, h)
	}
	return hits, nil
}

// azureSelectionReader answers what each workspace checked.
type azureSelectionReader interface {
	AzureSelection(ctx context.Context, workspaceID, projectID int64) ([]AzureCatalogItem, error)
}

// azureTargetsOf pairs what each workspace checked with its projects.
func azureTargetsOf(ctx context.Context, store azureSelectionReader, projects []ProjectRef) ([]siemAzureTarget, error) {
	items := map[int64][]AzureCatalogItem{}
	seen := map[string]bool{}
	out := []siemAzureTarget{}
	for _, p := range projects {
		// Two registrations of one project are one place to show a signal.
		key := fmt.Sprintf("%d|%s|%s", p.WorkspaceID, p.Cluster, p.Project)
		if p.WorkspaceID <= 0 || seen[key] {
			continue
		}
		seen[key] = true
		list, ok := items[p.WorkspaceID]
		if !ok {
			var err error
			if list, err = store.AzureSelection(ctx, p.WorkspaceID, AzureAnyProject); err != nil {
				return nil, err
			}
			items[p.WorkspaceID] = list
		}
		for _, item := range list {
			out = append(out, siemAzureTarget{project: p, item: item})
		}
	}
	return out, nil
}

// WithAzure lets the runner read Azure's activity log, and Entra ID's sign-in
// log where a Log Analytics workspace holds it.
func (r *SiemRuleRunner) WithAzure(m *AzureMonitor, store azureSelectionReader) *SiemRuleRunner {
	if r != nil && m != nil && store != nil {
		r.azure, r.azureChecks, r.signIns = m, store, NewAzureLogs(m)
	}
	return r
}
