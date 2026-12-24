package artemis

import (
	"context"
	"fmt"
	"maps"
	"slices"
	"strings"
	"time"
)

// Who signs in to Azure itself. Entra ID keeps its sign-in log to itself
// unless the organisation sends it to a Log Analytics workspace, as Microsoft
// recommends; when one the collector's principal can read has it, detection
// rules (SC-006 and up) look in it. Only sign-ins to Azure's management
// interface are read, not everyone's mail and documents.

// AzureSignIn is one account's sign-ins to Azure from one address.
type AzureSignIn struct {
	At      time.Time // the latest
	Account string    // a user's name, or an application's
	App     bool      // signed in with an application's own secret or certificate
	IP      string
	Country string // two letters
	// DeviceCode: approved on another device with a code.
	DeviceCode bool
	// Risk is Entra's own judgement: "", low, medium or high.
	Risk string
	// Failures are the wrong passwords and refused second factors of the same
	// account and address before it got in.
	Failures int
	Count    int
}

const (
	// azureManagementApp is Azure's management interface: the portal, az,
	// PowerShell and Terraform all sign in to it.
	azureManagementApp = "797f4846-ba00-4fd7-ba43-dac1f8f63013"
	// azureSignInWorkspaces bounds how many workspaces are asked for the log.
	azureSignInWorkspaces = 60
	azureSignInRows       = 5000
)

// azureSignInQuery reads both tables; the empty one stands in for a table the
// workspace does not have. 50126 is a wrong password, 50053 a locked account
// or a known bad address, 500121 a second factor refused or not answered.
var azureSignInQuery = `let signins = union isfuzzy=true
  (SigninLogs | project TimeGenerated, account = UserPrincipalName, app = "no", ip = IPAddress, country = Location, result = tostring(ResultType),
     resource = ResourceIdentity, protocol = AuthenticationProtocol, risk = RiskLevelDuringSignIn),
  (AADServicePrincipalSignInLogs | project TimeGenerated, account = ServicePrincipalName, app = "yes", ip = IPAddress, country = Location, result = tostring(ResultType),
     resource = ResourceIdentity, protocol = "", risk = "");
let entered = signins | where result == "0" and resource == "` + azureManagementApp + `"
  | summarize n = count(), at = max(TimeGenerated) by account, app, ip, country, protocol, risk;
let refused = signins | where app == "no" and result in ("50126", "50053", "500121")
  | summarize failures = count(), since = min(TimeGenerated) by account, ip;
entered | join kind=leftouter refused on account, ip
| project account, app, ip, country, protocol, risk, n, at, failures = iff(since < at, coalesce(failures, 0), 0)
| top ` + fmt.Sprint(azureSignInRows) + ` by at desc`

// signInWorkspaces are the workspaces that hold a sign-in log, looked for
// once an hour.
func (l *AzureLogs) signInWorkspaces(ctx context.Context) ([]string, error) {
	now := l.m.now()
	l.mu.Lock()
	if l.signIns.workspaces != nil && now.Before(l.signIns.at) {
		found := l.signIns.workspaces
		l.mu.Unlock()
		return found, nil
	}
	l.mu.Unlock()
	links, err := l.linksNow(ctx)
	if err != nil {
		return nil, err
	}
	customers := slices.Compact(slices.Sorted(maps.Values(links.workspaces)))
	if len(customers) > azureSignInWorkspaces {
		customers = customers[:azureSignInWorkspaces]
	}
	found, failed := []string{}, 0
	var last error
	for _, ws := range customers {
		rows, err := l.query(ctx, ws, `SigninLogs | take 1 | project TimeGenerated`, now.Add(-7*24*time.Hour), now)
		if err != nil {
			// One this principal may not read says nothing about the others.
			failed, last = failed+1, err
			continue
		}
		if len(rows) > 0 {
			found = append(found, ws)
		}
	}
	if len(customers) > 0 && failed == len(customers) {
		return nil, last
	}
	l.mu.Lock()
	l.signIns = azureDiag{at: now.Add(azureLinkKeep), workspaces: found}
	l.mu.Unlock()
	return found, nil
}

// SignInsReady reports whether some workspace has a sign-in log to read.
func (l *AzureLogs) SignInsReady(ctx context.Context) (bool, error) {
	found, err := l.signInWorkspaces(ctx)
	return len(found) > 0, err
}

// SignIns reads the sign-ins to Azure in [start, end).
func (l *AzureLogs) SignIns(ctx context.Context, start, end time.Time) ([]AzureSignIn, error) {
	workspaces, err := l.signInWorkspaces(ctx)
	if err != nil {
		return nil, err
	}
	out, seen := []AzureSignIn{}, map[AzureSignIn]bool{}
	for _, ws := range workspaces {
		rows, err := l.query(ctx, ws, azureSignInQuery, start, end)
		if err != nil {
			return nil, err
		}
		for _, row := range rows {
			s := AzureSignIn{At: azTime(row["at"]), Account: azStr(row["account"]), IP: azStr(row["ip"]), Country: strings.ToUpper(azStr(row["country"])),
				DeviceCode: strings.EqualFold(azStr(row["protocol"]), "deviceCode"), Failures: int(azNum(row["failures"])), Count: int(azNum(row["n"]))}
			s.App = azStr(row["app"]) == "yes"
			switch risk := strings.ToLower(azStr(row["risk"])); risk {
			case "low", "medium", "high":
				s.Risk = risk
			}
			// Two workspaces may be sent the same log.
			if s.At.IsZero() || seen[s] {
				continue
			}
			seen[s] = true
			out = append(out, s)
		}
	}
	return out, nil
}
