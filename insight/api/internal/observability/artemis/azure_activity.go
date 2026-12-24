package artemis

import (
	"context"
	"encoding/json"
	"net/http"
	"net/url"
	"regexp"
	"sort"
	"strings"
	"time"
)

// Azure's activity log: who changed, or asked for the keys of, what in a
// subscription. The collector's read-only principal may read it. Detection
// rules (SC-…) look in it for the steps that lead from a cloud account to the
// systems behind it.

// AzureActivity is one operation that succeeded.
type AzureActivity struct {
	At       time.Time
	Caller   string // a user's name, or an application's id
	IP       string
	Action   string // lower case, e.g. microsoft.sql/servers/firewallrules/write
	Resource string // lower case resource id
	// Detail is what the request asked for, as far as a rule reads it.
	Detail azureActivityDetail
}

type azureActivityDetail struct {
	// Roles are the role definitions a role assignment names (GUIDs).
	Roles []string
	// From and To are a firewall rule's addresses.
	From, To string
}

const (
	// azureActivityLag: Azure publishes an operation up to twenty minutes late.
	azureActivityLag = 20 * time.Minute
	// azureActivityPages bounds one read; a page has about 200 events.
	azureActivityPages = 100
)

var (
	azureRoleID     = regexp.MustCompile(`(?i)roledefinitions/([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})`)
	azureFirewallIP = regexp.MustCompile(`(?i)(start|end)ipaddress\W+((?:\d{1,3}\.){3}\d{1,3})`)
	azureCaller     = regexp.MustCompile(`^[A-Za-z0-9._@#+-]{1,128}$`)
)

type azureActivityEvent struct {
	Caller        string `json:"caller"`
	CorrelationID string `json:"correlationId"`
	OperationID   string `json:"operationId"`
	ResourceID    string `json:"resourceId"`
	Authorization struct {
		Scope string `json:"scope"`
	} `json:"authorization"`
	HTTPRequest struct {
		IP string `json:"clientIpAddress"`
	} `json:"httpRequest"`
	Claims map[string]any `json:"claims"`
	Name   struct {
		Value string `json:"value"`
	} `json:"operationName"`
	Status struct {
		Value string `json:"value"`
	} `json:"status"`
	At         time.Time       `json:"eventTimestamp"`
	Properties json.RawMessage `json:"properties"`
}

// ActivityLog reads a subscription's operations in (start, end].
func (m *AzureMonitor) ActivityLog(ctx context.Context, subscription string, start, end time.Time) ([]AzureActivity, error) {
	token, err := m.token(ctx, azureManagement)
	if err != nil {
		return nil, err
	}
	base := m.management + "/subscriptions/" + url.PathEscape(subscription) + "/providers/Microsoft.Insights/eventtypes/management/values"
	const stamp = "2006-01-02T15:04:05.0000000Z"
	next := base + "?" + url.Values{"api-version": {"2015-04-01"},
		"$filter": {"eventTimestamp ge '" + start.UTC().Format(stamp) + "' and eventTimestamp le '" + end.UTC().Format(stamp) + "'"}}.Encode()
	events := []azureActivityEvent{}
	for page := 0; next != "" && page < azureActivityPages; page++ {
		req, err := http.NewRequestWithContext(ctx, http.MethodGet, next, nil)
		if err != nil {
			return nil, err
		}
		req.Header.Set("Authorization", "Bearer "+token)
		var body struct {
			Value    []azureActivityEvent `json:"value"`
			NextLink string               `json:"nextLink"`
		}
		if err := m.do(req, &body); err != nil {
			return nil, err
		}
		events = append(events, body.Value...)
		next = body.NextLink
		// The token goes only to Azure's own address.
		if !strings.HasPrefix(next, m.management+"/") {
			next = ""
		}
	}
	return azureActivities(events, start, end), nil
}

// azureActivities keeps the operations that succeeded. What was asked for is
// often only in the event that says the operation started, so an operation's
// events are read together.
func azureActivities(events []azureActivityEvent, start, end time.Time) []AzureActivity {
	key := func(e azureActivityEvent) string {
		return e.CorrelationID + "|" + strings.ToLower(e.Name.Value) + "|" + strings.ToLower(e.ResourceID)
	}
	details := map[string]azureActivityDetail{}
	for _, e := range events {
		k := key(e)
		d := details[k]
		// The request is JSON inside a JSON string: read past its escapes.
		text := strings.ReplaceAll(string(e.Properties), `\`, "")
		for _, m := range azureRoleID.FindAllStringSubmatch(text, 10) {
			if id := strings.ToLower(m[1]); !containsString(d.Roles, id) {
				d.Roles = append(d.Roles, id)
			}
		}
		for _, m := range azureFirewallIP.FindAllStringSubmatch(text, 4) {
			if strings.EqualFold(m[1], "start") {
				d.From = m[2]
			} else {
				d.To = m[2]
			}
		}
		details[k] = d
	}
	out, seen := []AzureActivity{}, map[string]bool{}
	for _, e := range events {
		k := key(e)
		if !strings.HasPrefix(strings.ToLower(e.Status.Value), "succe") || !e.At.After(start) || e.At.After(end) || seen[k] {
			continue
		}
		seen[k] = true
		a := AzureActivity{At: e.At.UTC(), Caller: e.Caller, IP: e.HTTPRequest.IP, Action: strings.ToLower(e.Name.Value), Resource: strings.ToLower(e.ResourceID), Detail: details[k]}
		if a.Resource == "" {
			a.Resource = strings.ToLower(e.Authorization.Scope)
		}
		if a.IP == "" {
			a.IP, _ = e.Claims["ipaddr"].(string)
		}
		if a.Caller == "" {
			a.Caller, _ = e.Claims["appid"].(string)
		}
		out = append(out, a)
	}
	sort.SliceStable(out, func(i, j int) bool { return out[i].At.Before(out[j].At) })
	return out
}

// azureActedOn is what an operation was done to: the database server for a
// firewall rule of it, the resource, group or subscription for a role on it.
func azureActedOn(resource string) string {
	for _, part := range []string{"/providers/microsoft.authorization/", "/providers/microsoft.insights/", "/firewallrules/", "/runcommands/"} {
		if i := strings.LastIndex(resource, part); i > 0 {
			resource = resource[:i]
		}
	}
	return strings.TrimSuffix(resource, "/")
}

func azureWithin(id, parent string) bool { return id == parent || strings.HasPrefix(id, parent+"/") }

// azureTouches reports whether an operation on scope concerns a checked
// resource, and the name of what it was done to.
func azureTouches(scope string, item AzureCatalogItem) (string, bool) {
	id := strings.ToLower(item.ID)
	if azureWithin(scope, id) {
		return item.Name, true
	}
	if scope == "" || !azureWithin(id, scope) {
		return "", false
	}
	if scope == "/subscriptions/"+strings.ToLower(item.SubscriptionID) {
		// A name such as "Shop (prod)" cannot name a signal; the ID always can.
		if ValidLabel(item.SubscriptionName) {
			return item.SubscriptionName, true
		}
		return item.SubscriptionID, true
	}
	return scope[strings.LastIndexByte(scope, '/')+1:], true
}
