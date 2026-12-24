package artemis

import (
	"errors"
	"fmt"
	"regexp"
	"sort"
	"strings"
	"time"
)

// SIEM phase S1 (docs/observability/OBSERVABILITY_SIEM_PLAN.md): detection
// rules. A rule reads one source the hub already keeps and turns what it
// finds into the signals S0 makes (siemBatch → IngestSiem): one signal per
// rule and workload, host or database server, with suppression and the
// timeline. Every query is built here from fixed parts and checked values; the
// page sends a search in the explorers' syntax, never a query language.

// SiemSource is a place rules read.
type SiemSource struct {
	ID    string `json:"id"`
	Label string `json:"label"`
	// Scope is what a signal is about: workload, host or database.
	Scope string `json:"scope"`
	// Heavy sources (application logs) are read only for the workspaces that
	// turn a rule on, and a test reads one hour of them instead of a day.
	Heavy bool `json:"heavy"`
	// Custom: a workspace can write its own rules over it.
	Custom bool `json:"custom"`
	// selector is the stream matchers without braces, filter the pipeline
	// every read starts with; project: the streams carry the project label.
	selector, filter string
	project          bool
}

var siemSources = []SiemSource{
	{ID: "app_logs", Label: "Application logs", Scope: "workload", Heavy: true, Custom: true, project: true,
		selector: `namespace!="", source!~"dbo|rum|mobile|tetragon|artemis-threat|artemis-sbom|journal|file|eventlog|docker"`},
	{ID: "processes", Label: "Programs started in containers", Scope: "workload", Custom: true,
		selector: `source="tetragon"`, filter: ` |= "event=process_exec"`},
	{ID: "hosts", Label: "Host logs (journal and log files)", Scope: "host", Custom: true, project: true, selector: `source=~"journal|file"`},
	{ID: "host_containers", Label: "Docker containers on hosts", Scope: "host", Custom: true, project: true, selector: `source="docker"`},
	{ID: "windows", Label: "Windows event log", Scope: "host", Custom: true, project: true, selector: `source="eventlog"`},
	{ID: "sap", Label: "SAP security audit log", Scope: "host", Custom: true, project: true, selector: `source="sap"`},
	{ID: "databases", Label: "Database sessions", Scope: "database", Custom: true, project: true, selector: `source="dbo"`},
	{ID: "threats", Label: "Agent runtime detections", Scope: "workload", selector: `source="artemis-threat"`},
	{ID: "posture", Label: "Configuration checks", Scope: "workload"},
	{ID: "network", Label: "Network connections", Scope: "workload"},
	{ID: siemAzureSource, Label: "Azure activity log", Scope: "cloud"},
	{ID: siemSignInSource, Label: "Azure sign-ins", Scope: "cloud"},
}

func siemSourceOf(id string) (SiemSource, bool) {
	for _, s := range siemSources {
		if s.ID == id {
			return s, true
		}
	}
	return SiemSource{}, false
}

// SiemSources are the sources a custom rule can read, for the editor.
func SiemSources() []SiemSource {
	out := []SiemSource{}
	for _, s := range siemSources {
		if s.Custom {
			out = append(out, s)
		}
	}
	return out
}

// Rule kinds.
const (
	siemThreshold   = "threshold"   // N matching lines per workload, host or server in a window
	siemNewValue    = "new_value"   // a value not seen there in the last 7 days
	siemSequence    = "sequence"    // one step, then another from the same place
	siemCorrelation = "correlation" // an agent detection and a fact about its workload
	siemVolume      = "volume"      // far more of something than the workload ever had
	siemDrift       = "drift"       // a configuration check that newly fails
)

// SiemDetectionRule is one detection rule, built in or written in a workspace.
type SiemDetectionRule struct {
	SiemRule
	Kind      string `json:"kind"`
	Source    string `json:"source"`
	Query     string `json:"query,omitempty"`
	Window    int    `json:"window_minutes"`
	Threshold int    `json:"threshold"`
	// Logic says in words what fires the rule.
	Logic     string `json:"logic"`
	DefaultOn bool   `json:"default_on"`
	BuiltIn   bool   `json:"built_in"`
	// A custom rule's workspace and authors.
	Cluster   string     `json:"cluster,omitempty"`
	Project   string     `json:"project,omitempty"`
	CreatedBy string     `json:"created_by,omitempty"`
	UpdatedBy string     `json:"updated_by,omitempty"`
	UpdatedAt *time.Time `json:"updated_at,omitempty"`

	// What a built-in rule reads beyond Query, fixed here.
	pipeline     string         // a LogQL pipeline, used as is
	valueField   string         // new value: a logfmt field of the line
	valuePattern *regexp.Regexp // new value: group 1 of a line
	valueIs      string         // new value: what it names, "" (a user), valueProgram, valueCountry or valueDestination
	remote       string         // new value on "network": the flows' remote_service that counts as reaching the value
	lookback     time.Duration  // correlation and sequence: how far back a window looks
	login        loginLines     // sequence: how the source writes logins
	controls     []string       // drift: the posture checks
	clusterWide  bool           // drift: cluster-wide objects instead of workloads
}

// siemLearning is how long a new-value rule only learns what is usual for a
// host, server or cluster before it reports what is new there.
const siemLearning = 7 * 24 * time.Hour

// sshd's lines are matched on the message alone: the journal keeps the
// message without "sshd[pid]:" (the unit is a label), syslog files keep both.
// The address and port they name tell them from other programs' lines.
var (
	sshFailure = regexp.MustCompile(`(?i)(failed (?:password|publickey) for .*from \S+ port \d+|invalid user .*from \S+ port \d+)`)
	sshSuccess = regexp.MustCompile(`(?i)accepted (password|publickey|keyboard-interactive)\S* for (\S+) from (\S+) port \d+`)
	sshFrom    = regexp.MustCompile(`(?i)\bfrom (\S+?)(?: port \d+)?(?:\s|$)`)
	sshUser    = regexp.MustCompile(`(?i)(?:invalid user|for(?: invalid user)?) (\S+) from`)
)

// What a new-value rule's value names, when it is not a user.
const (
	valueProgram     = "program"
	valueCountry     = "country"
	valueDestination = "destination"
)

// Requests to a web shell, as an access log names them: a script inside a
// folder for uploads or pictures, a script with the name of a known shell, or
// a parameter that carries a system command.
const (
	webShellScript = `\.(?:php[3-8]?|phtml|phar|jspx?|aspx?|ashx|asmx|cfm)(?:[?/;" ]|$)`
	webShellPath   = `/(?:uploads?|images?|img|pictures?|photos?|attachments?|avatars?|thumbnails?|userfiles)/[^" ?]*` + webShellScript +
		`|/(?:c99|r57|b374k|wso\d*|webshell|cmdshell|jspspy|aspxspy|antsword|behinder|godzilla|regeorg|neoregeorg)` + webShellScript
	webShellCommand = `[?&"](?:cmd|exec|command)=(?:whoami|id|uname|hostname|ipconfig|ifconfig|systeminfo|net(?:%20|\+)|cat(?:%20|\+)|dir\b|ls\b|powershell|cmd\.exe)`
	// Combined access logs, then the agent's IIS lines. Only answered (2xx)
	// requests: a scanner guessing names gets 404s and is SA-003's.
	webShellRequest = `(?i)(?:"(?:GET|POST) [^" ]*(?:` + webShellPath + `|` + webShellCommand + `)[^"]*" 2\d\d\b` +
		`|\bmethod=(?:GET|POST) path=(?:[^ ]*(?:` + webShellPath + `)|.*` + webShellCommand + `).*\bstatus=2\d\d\b)`
)

var webShellSteps = struct{ check, contain []string }{
	check: []string{"Open the file the request names on the server: is it part of the release, and when was it written?",
		"Read what the server did right after: other signals on it, new programs, new connections.",
		"List every address that asked for the same file, and what else those addresses asked for."},
	contain: []string{"Take the server out of traffic and keep a copy of the file, the access log and the disk before cleaning.",
		"Stop script files from running in upload folders.",
		"Rotate every password and key the application could read: databases, SAP and other systems it reaches.",
		"Close the upload or the vulnerability that let the file in before putting the server back."},
}

// loginLines read logins out of a source's lines: ok matches a successful
// one, failed a refused one, user and from their group 1.
type loginLines struct{ ok, failed, user, from *regexp.Regexp }

var (
	sshLogins = loginLines{ok: sshSuccess, failed: sshFailure, user: sshUser, from: sshFrom}
	// The agent's lines for the Windows Security log (0.24.0).
	windowsLogins = loginLines{ok: regexp.MustCompile(`^event=login `), failed: regexp.MustCompile(`^event=login_failed `),
		user: windowsUser, from: regexp.MustCompile(` ip=(\S+)`)}
	// The agent's lines for SAP's Security Audit Log (0.24.0).
	sapLogins = loginLines{ok: regexp.MustCompile(`^event=sap_(rfc_)?logon `), failed: regexp.MustCompile(`^event=sap_(rfc_)?logon_failed `),
		user: windowsUser, from: regexp.MustCompile(` (?:ip|terminal)="?([^" ]+)`)}
	windowsUser = regexp.MustCompile(` user="?([^" ]+)`)
)

// siemBuiltinRules are the rules every cluster runs (application-log rules
// only where a workspace turns them on). Thresholds were checked against a
// week of the hub's data on 2026-12-15 so a quiet cluster stays quiet.
var siemBuiltinRules = []SiemDetectionRule{
	{SiemRule: SiemRule{ID: "SE-001", Title: "Several attack techniques on one workload", Severity: "high", Tactic: "Execution",
		What:    "The agent detected two or more different techniques on the same workload within an hour, for example a shell followed by a program run from /tmp.",
		Why:     "One detection can be an odd maintenance task; different techniques in a row look like someone working through an intrusion step by step.",
		Check:   []string{"Read the samples in order: which program came first and what started it.", "Ask the workload's owners whether anyone was working in its containers at that time.", "Open the workload's other signals for the same hour."},
		Contain: []string{"If nobody can explain it, restart the workload from its image so changes made inside the containers are gone.", "Rotate the secrets the workload can read."},
		Benign:  "A debugging session where an engineer opened a shell and ran tools by hand."},
		Kind: siemCorrelation, Source: "threats", Window: 5, Threshold: 2, lookback: time.Hour, DefaultOn: true,
		Logic: "Two or more different agent detections (not counting new programs) on one workload within 1 hour"},
	{SiemRule: SiemRule{ID: "SE-002", Title: "Same detection on many workloads", Severity: "high", Tactic: "Lateral Movement", TechniqueID: "T1570", Technique: "Lateral Tool Transfer",
		What:    "The agent made the same detection on this workload and on two or more other workloads of the cluster within an hour. Each workload gets this signal; the samples say how many others there are.",
		Why:     "Something spreading between workloads, or a compromised image or base image rolled out to several services, looks like this.",
		Check:   []string{"Filter Signals by this rule to see the workloads in your applications that have it; others on the cluster belong to other teams.", "Check whether the workloads were deployed or restarted together at that time.", "Look for a shared image or base image among the workloads."},
		Contain: []string{"If it is not a known rollout, stop the rollout and roll the workloads back to their previous images."},
		Benign:  "A new image version that runs a package manager or a shell at start, deployed to several services at once."},
		Kind: siemCorrelation, Source: "threats", Window: 5, Threshold: 3, lookback: time.Hour, DefaultOn: true,
		Logic: "One agent detection on 3 or more workloads of a cluster within 1 hour"},
	{SiemRule: SiemRule{ID: "SE-003", Title: "Detection on a workload with a known-exploited vulnerability", Severity: "critical", Tactic: "Initial Access", TechniqueID: "T1190", Technique: "Exploit Public-Facing Application",
		What:    "The agent made a detection on a workload whose image carries a vulnerability on the CISA list of known-exploited vulnerabilities.",
		Why:     "Attackers use those vulnerabilities in the wild; a runtime detection on such a workload may be the exploit's first step.",
		Check:   []string{"Open the workload's vulnerabilities and read the known-exploited ones.", "Match the detection's program and time to the vulnerable component's traffic."},
		Contain: []string{"Update the vulnerable package or image first.", "Restart the workload from a fixed image and rotate its secrets."},
		Benign:  "A detection unrelated to the vulnerability, for example a scheduled maintenance script."},
		Kind: siemCorrelation, Source: "threats", Window: 5, Threshold: 1, lookback: 5 * time.Minute, DefaultOn: true,
		Logic: "An agent detection (high or critical) on a workload whose image has a known-exploited vulnerability"},
	{SiemRule: SiemRule{ID: "SE-004", Title: "Detection on a workload reachable from outside", Severity: "high", Tactic: "Initial Access", TechniqueID: "T1190", Technique: "Exploit Public-Facing Application",
		What:    "The agent made a detection on a workload that receives connections from the internet or through an ingress.",
		Why:     "A workload others can reach is where an intrusion from outside starts.",
		Check:   []string{"Look at the requests the workload served just before the detection (its traces and logs).", "Check whether the program in the samples belongs to the application."},
		Contain: []string{"Restart the workload from its image.", "Block the client addresses that sent the requests before the detection."},
		Benign:  "An application that runs helper programs as part of answering requests."},
		Kind: siemCorrelation, Source: "threats", Window: 5, Threshold: 1, lookback: 5 * time.Minute, DefaultOn: true,
		Logic: "An agent detection (high or critical) on a workload that receives connections from the internet or through an ingress"},
	{SiemRule: SiemRule{ID: "SP-001", Title: "Privileged workload appeared", Severity: "high", Tactic: "Privilege Escalation", TechniqueID: "T1611", Technique: "Escape to Host",
		What:    "A workload now runs privileged, mounts the container runtime socket or a writable host path, shares the host's process namespace or network, or adds a dangerous capability, and did not in the 24 hours before.",
		Why:     "Each of these lets a container reach its node; a new one is either a deliberate change or someone preparing an escape.",
		Check:   []string{"Find the deployment that changed the workload and who approved it.", "Read the workload's manifest for the setting the check names."},
		Contain: []string{"Roll the workload back to its previous manifest if nobody owns the change."},
		Benign:  "A new monitoring or storage agent installed on purpose."},
		Kind: siemDrift, Source: "posture", Window: 5, Threshold: 1, DefaultOn: true, controls: []string{"AE-001", "AE-002", "AE-004", "AE-005", "AE-006", "AE-009"},
		Logic: "A workload newly fails AE-001, AE-002, AE-004, AE-005, AE-006 or AE-009 (none of them in the 24 hours before)"},
	{SiemRule: SiemRule{ID: "SP-002", Title: "Cluster-wide admin access granted", Severity: "high", Tactic: "Persistence", TechniqueID: "T1098.006", Technique: "Additional Container Cluster Roles",
		What:    "A user or service account was bound to cluster-admin, or a cluster role that grants every verb or reads every secret appeared.",
		Why:     "Whoever holds such a role controls the whole cluster; attackers add one to keep their access.",
		Check:   []string{"Find who created the binding or role and when (the cluster's audit log).", "Check whether a tool install asked for it."},
		Contain: []string{"Delete the binding if nobody owns it, then rotate the subject's credentials."},
		Benign:  "An operator or CI tool installed with cluster-wide rights on purpose."},
		Kind: siemDrift, Source: "posture", Window: 5, Threshold: 1, DefaultOn: true, controls: []string{"AE-201", "AE-203", "AE-204"}, clusterWide: true,
		Logic: "A cluster-wide object newly fails AE-201, AE-203 or AE-204"},
	{SiemRule: SiemRule{ID: "SP-003", Title: "Anonymous access granted", Severity: "critical", Tactic: "Initial Access", TechniqueID: "T1078.001", Technique: "Default Accounts",
		What:    "A role was bound to anonymous or unauthenticated users, beyond the bindings Kubernetes makes itself.",
		Why:     "Anyone who can reach the API server gets the role's rights without signing in.",
		Check:   []string{"Read the binding's role: what can an anonymous caller do now?", "Find who created the binding."},
		Contain: []string{"Delete the binding."},
		Benign:  "Rarely; a public health endpoint opened on purpose."},
		Kind: siemDrift, Source: "posture", Window: 5, Threshold: 1, DefaultOn: true, controls: []string{"AE-202"}, clusterWide: true,
		Logic: "A binding newly fails AE-202"},
	{SiemRule: SiemRule{ID: "SH-001", Title: "SSH password guessing on a host", Severity: "medium", Tactic: "Credential Access", TechniqueID: "T1110", Technique: "Brute Force",
		What:    "Twenty or more failed SSH logins on one host within 10 minutes.",
		Why:     "Someone is trying passwords; on a host reachable from outside this is common, inside a private network it is not.",
		Check:   []string{"Read the addresses and user names in the samples.", "Check whether the host accepts passwords at all (it should not)."},
		Contain: []string{"Block the addresses.", "Turn off password logins in sshd_config."},
		Benign:  "A script or monitoring tool with an expired password retrying."},
		Kind: siemThreshold, Source: "hosts", Window: 10, Threshold: 20, DefaultOn: true,
		pipeline: ` |~ "(?i)(failed (password|publickey) for .*from \\S+ port \\d+|invalid user .*from \\S+ port \\d+)"`,
		Logic:    "20 or more failed SSH logins on one host in 10 minutes"},
	{SiemRule: SiemRule{ID: "SH-002", Title: "SSH login after repeated failures", Severity: "high", Tactic: "Credential Access", TechniqueID: "T1110.001", Technique: "Password Guessing",
		What:    "An address that failed to log in over SSH five or more times then logged in within 30 minutes.",
		Why:     "A guessed password looks exactly like this.",
		Check:   []string{"Ask the account's owner whether they logged in from that address.", "Read what the session did (shell history, sudo, new files)."},
		Contain: []string{"Lock the account and change its password.", "Block the address."},
		Benign:  "A person who mistyped their password several times."},
		Kind: siemSequence, Source: "hosts", Window: 5, Threshold: 5, lookback: 30 * time.Minute, DefaultOn: true, login: sshLogins,
		pipeline: ` |~ "(?i)(failed (password|publickey) for .*from \\S+ port \\d+|invalid user .*from \\S+ port \\d+|accepted (password|publickey|keyboard-interactive)\\S* for \\S+ from \\S+ port \\d+)"`,
		Logic:    "5 or more failed SSH logins from one address, then a successful login from it, within 30 minutes"},
	{SiemRule: SiemRule{ID: "SH-003", Title: "Root logged in over SSH", Severity: "medium", Tactic: "Initial Access", TechniqueID: "T1078.003", Technique: "Local Accounts",
		What:    "Someone logged in to a host as root over SSH.",
		Why:     "Root logins hide who did what; hosts usually allow only personal accounts and sudo.",
		Check:   []string{"Find who used the root password or key at that time."},
		Contain: []string{"Set PermitRootLogin no in sshd_config."},
		Benign:  "An automation that still logs in as root."},
		Kind: siemThreshold, Source: "hosts", Window: 5, Threshold: 1, DefaultOn: true,
		pipeline: ` |~ "(?i)(accepted \\S+ for root from \\S+ port \\d+|sshd:session\\): session opened for user root\\b)"`,
		Logic:    "A successful SSH login as root"},
	{SiemRule: SiemRule{ID: "SH-004", Title: "Local account created or added to an admin group", Severity: "medium", Tactic: "Persistence", TechniqueID: "T1136.001", Technique: "Create Account: Local Account",
		What:    "A user or group for a person was created on a host (ID 0, or 1000 and up: packages' system accounts are left out), or a user was added to sudo, wheel, admin or docker (as good as root).",
		Why:     "A new local account is a way back in that survives password changes of the real accounts.",
		Check:   []string{"Find who ran the command (sudo lines just before).", "Check whether a configuration tool manages the host's accounts."},
		Contain: []string{"Remove the account or group membership if nobody owns it."},
		Benign:  "An administrator adding a colleague."},
		Kind: siemThreshold, Source: "hosts", Window: 5, Threshold: 1, DefaultOn: true,
		pipeline: ` |~ "(?i)(new user: name=[^,]+, UID=(0|[1-9]\\d{3,})\\b|new group: name=[^,]+, GID=(0|[1-9]\\d{3,})\\b|add '?[^' ]+'? to (shadow )?group '?(sudo|wheel|admin|docker)\\b|user \\S+ added by \\S+ to group (sudo|wheel|admin|docker)\\b)"`,
		Logic:    "A new user or group with ID 0 or 1000 and up, or a user added to sudo, wheel, admin or docker"},
	{SiemRule: SiemRule{ID: "SH-005", Title: "New account logging in over SSH", Severity: "low", Tactic: "Initial Access", TechniqueID: "T1078", Technique: "Valid Accounts",
		What:    "An account opened an SSH session on a host where it had not in the last 7 days.",
		Why:     "Stolen credentials are often used on hosts their owner never touches.",
		Check:   []string{"Ask the account's owner whether they logged in to this host."},
		Contain: []string{"Lock the account if its owner did not log in."},
		Benign:  "A new team member, or someone covering for a colleague."},
		Kind: siemNewValue, Source: "hosts", Window: 10, Threshold: 1, DefaultOn: true,
		pipeline:     ` |= "sshd:session): session opened for user"`,
		valuePattern: regexp.MustCompile(`pam_unix\(sshd:session\): session opened for user ([A-Za-z0-9._@-]{1,64})`),
		Logic:        "An SSH session for an account not seen on the host in the last 7 days (after 7 days of learning)"},
	{SiemRule: SiemRule{ID: "SH-006", Title: "New account using sudo", Severity: "medium", Tactic: "Privilege Escalation", TechniqueID: "T1548.003", Technique: "Sudo and Sudo Caching",
		What:    "An account became root with sudo on a host where it had not in the last 7 days.",
		Why:     "Using sudo for the first time on a host is how stolen accounts gain control of it.",
		Check:   []string{"Ask the account's owner what they ran.", "Read the commands sudo logged just before the session."},
		Contain: []string{"Remove the account from the sudoers if it should not have them."},
		Benign:  "A new administrator on the host."},
		Kind: siemNewValue, Source: "hosts", Window: 10, Threshold: 1, DefaultOn: true,
		pipeline:     ` |= "sudo:session): session opened for user root"`,
		valuePattern: regexp.MustCompile(`session opened for user root(?:\(uid=0\))? by ([A-Za-z0-9._@-]{1,64})`),
		Logic:        "A sudo to root by an account not seen doing so on the host in the last 7 days (after 7 days of learning)"},
	{SiemRule: SiemRule{ID: "SH-007", Title: "Request to a possible web shell on a host", Severity: "high", Tactic: "Persistence", TechniqueID: "T1505.003", Technique: "Server Software Component: Web Shell",
		What:    "A web server on a host answered a request for a script inside an upload or picture folder, for a file named like a known web shell, or with a system command in its parameters.",
		Why:     "A web shell is a small script an attacker leaves on a web server to run commands through the browser. It is how a break-in on one web application turns into a way into the network behind it.",
		Check:   webShellSteps.check,
		Contain: webShellSteps.contain,
		Benign:  "An application that keeps its own scripts in a folder with one of those names."},
		Kind: siemThreshold, Source: "hosts", Window: 5, Threshold: 1, DefaultOn: true, pipeline: " |~ " + quote(webShellRequest),
		Logic: "An answered (2xx) request for a script in an upload or picture folder, for a known web shell's name, or with a system command as a parameter"},
	{SiemRule: SiemRule{ID: "SW-001", Title: "Password guessing on a Windows host", Severity: "medium", Tactic: "Credential Access", TechniqueID: "T1110", Technique: "Brute Force",
		What:    "Twenty or more failed logins on one Windows host within 10 minutes.",
		Why:     "Someone is trying passwords. Inside a private network that is rarely background noise: it is often an intruder moving on from another machine.",
		Check:   []string{"Read the addresses and user names in the samples: one user from many addresses, or many users from one?", "Open the machine the attempts come from and read its signals."},
		Contain: []string{"Block the addresses, and isolate the machine they belong to if it is one of yours.", "Allow Remote Desktop only through a gateway with a second factor."},
		Benign:  "A service or scheduled task with an expired password."},
		Kind: siemThreshold, Source: "windows", Window: 10, Threshold: 20, DefaultOn: true, pipeline: ` |= "event=login_failed"`,
		Logic: "20 or more failed logins on one Windows host in 10 minutes (agent 0.24.0 or newer)"},
	{SiemRule: SiemRule{ID: "SW-002", Title: "Remote Desktop login after repeated failures", Severity: "high", Tactic: "Credential Access", TechniqueID: "T1110.001", Technique: "Password Guessing",
		What:    "An address that failed to log in to a Windows host five or more times then opened a Remote Desktop session there within 30 minutes.",
		Why:     "A guessed password looks exactly like this.",
		Check:   []string{"Ask the account's owner whether they logged in from that address.", "Read what the session did: new services, new accounts, antivirus switched off."},
		Contain: []string{"Sign the session out, lock the account and change its password.", "Block the address."},
		Benign:  "A person who mistyped their password several times."},
		Kind: siemSequence, Source: "windows", Window: 5, Threshold: 5, lookback: 30 * time.Minute, DefaultOn: true, login: windowsLogins,
		pipeline: ` |~ "^event=login(_failed)? "`,
		Logic:    "5 or more failed logins from one address, then a Remote Desktop session from it, within 30 minutes (agent 0.24.0 or newer)"},
	{SiemRule: SiemRule{ID: "SW-003", Title: "New account over Remote Desktop", Severity: "low", Tactic: "Lateral Movement", TechniqueID: "T1021.001", Technique: "Remote Desktop Protocol",
		What:    "An account opened a Remote Desktop session on a host where it had not in the last 7 days.",
		Why:     "Stolen credentials are often used on hosts their owner never touches.",
		Check:   []string{"Ask the account's owner whether they logged in to this host."},
		Contain: []string{"Sign the session out and lock the account if its owner did not log in."},
		Benign:  "A new administrator, or someone covering for a colleague."},
		Kind: siemNewValue, Source: "windows", Window: 10, Threshold: 1, DefaultOn: true, pipeline: ` |~ "^event=login "`, valuePattern: windowsUser,
		Logic: "A Remote Desktop session of an account not seen on the host in the last 7 days (after 7 days of learning, agent 0.24.0 or newer)"},
	{SiemRule: SiemRule{ID: "SW-004", Title: "Windows account created or made an administrator", Severity: "medium", Tactic: "Persistence", TechniqueID: "T1136", Technique: "Create Account",
		What:    "An account was created on a Windows host or in its domain, or one was added to Administrators, Remote Desktop Users, or Domain, Schema or Enterprise Admins.",
		Why:     "A new account, or more rights for an old one, is a way back in that survives password changes.",
		Check:   []string{"Find who did it (the by field in the samples) and whether they meant to.", "On a domain controller, check the same account on every other host."},
		Contain: []string{"Disable the account or take it out of the group if nobody owns the change.", "Treat the account that made the change as stolen."},
		Benign:  "An administrator adding a colleague or a service account."},
		Kind: siemThreshold, Source: "windows", Window: 5, Threshold: 1, DefaultOn: true, pipeline: ` |~ "^event=(account_created|admin_added) "`,
		Logic: "An account created, or added to a group of administrators or Remote Desktop users (agent 0.24.0 or newer)"},
	{SiemRule: SiemRule{ID: "SW-005", Title: "Windows service that runs a command", Severity: "high", Tactic: "Lateral Movement", TechniqueID: "T1569.002", Technique: "System Services: Service Execution",
		What:    "A service was installed that starts a command line or PowerShell, or a program in a temporary or public folder, an administrative share or PsExec's place.",
		Why:     "Tools that run commands on another machine, PsExec and its imitators, do it by installing such a service. Ransomware spreads this way.",
		Check:   []string{"Read the path in the samples: what does the service start?", "Find the machine and account it came from: network logins on this host just before.", "Look for the same service on other hosts."},
		Contain: []string{"Isolate the host, then stop and delete the service.", "Change the password of the administrator account that was used."},
		Benign:  "An administrator using PsExec, or a deployment tool. Agree on which hosts may, and suppress those."},
		Kind: siemThreshold, Source: "windows", Window: 5, Threshold: 1, DefaultOn: true,
		pipeline: ` |= "event=service_installed" |~ ` + quote(`(?i)(%comspec%|\bcmd(\.exe)?\\*"? +/|powershell|\bpwsh\b|psexesvc|\\temp\\|\\tmp\\|\\users\\+public\\|\\perflogs\\|admin\$|\\\\127\.0\.0\.1)`),
		Logic:    "A new service whose program is a command line, PowerShell or PsExec, or lies in a temporary folder, a public folder or an administrative share (agent 0.24.0 or newer)"},
	{SiemRule: SiemRule{ID: "SW-006", Title: "Windows log cleared or antivirus switched off", Severity: "high", Tactic: "Defense Evasion", TechniqueID: "T1562.001", Technique: "Impair Defenses: Disable or Modify Tools",
		What:    "The Security or System event log was cleared, or Microsoft Defender's real-time protection was switched off.",
		Why:     "Nobody needs to do this in daily work. Intruders do it to hide what they did, and right before they encrypt files.",
		Check:   []string{"Who was logged in to the host at that time?", "Read the host's other signals of the last hours: Artemis still has the lines that were cleared."},
		Contain: []string{"Isolate the host from the network now, and keep it running for evidence.", "Switch protection back on, and lock it with tamper protection."},
		Benign:  "Another antivirus product being installed, or a host being rebuilt."},
		Kind: siemThreshold, Source: "windows", Window: 5, Threshold: 1, DefaultOn: true, pipeline: ` |~ "^event=(log_cleared|antivirus_off) "`,
		Logic: "An event log cleared, or Defender's real-time protection off (agent 0.24.0 or newer)"},
	{SiemRule: SiemRule{ID: "SW-007", Title: "Malware found on a Windows host", Severity: "high", Tactic: "Execution", TechniqueID: "T1204.002", Technique: "User Execution: Malicious File",
		What:    "Microsoft Defender found malware on a host. The samples name the threat, the file and the program that touched it.",
		Why:     "Defender may have stopped this file, but something brought it there, and the next one may not be known.",
		Check:   []string{"Which program wrote or ran the file? A web server's (w3wp.exe) means a break-in through a web application.", "Did Defender remove it, or only report it?", "Look for the same file and threat on other hosts."},
		Contain: []string{"Isolate the host until you know how the file arrived.", "Change the passwords of accounts used on it."},
		Benign:  "A test file, or an administrator's tool that Defender treats as unwanted."},
		Kind: siemThreshold, Source: "windows", Window: 5, Threshold: 1, DefaultOn: true, pipeline: ` |~ "^event=malware_found "`,
		Logic: "A detection by Microsoft Defender (agent 0.24.0 or newer)"},
	{SiemRule: SiemRule{ID: "ER-001", Title: "Password guessing on SAP", Severity: "medium", Tactic: "Credential Access", TechniqueID: "T1110", Technique: "Brute Force",
		What:    "Twenty or more refused SAP logins on one application server within 10 minutes, in SAP GUI or over RFC.",
		Why:     "Someone is trying passwords or walking through user names. SAP holds the money and the staff records, so it is what an intruder in the network looks for.",
		Check:   []string{"Read the users and addresses in the samples: one user from many places, or many users from one?", "Open the machine the attempts come from and read its signals.", "Look for users SAP locked in the same minutes (event=sap_user_locked)."},
		Contain: []string{"Block the address, and isolate the machine if it is one of yours.", "Allow SAP GUI and RFC only from the networks that need them."},
		Benign:  "An interface whose technical user has an old password."},
		Kind: siemThreshold, Source: "sap", Window: 10, Threshold: 20, DefaultOn: true, pipeline: ` |~ "^event=sap_(rfc_)?logon_failed "`,
		Logic: "20 or more refused SAP logins on one application server in 10 minutes (agent 0.24.0 or newer)"},
	{SiemRule: SiemRule{ID: "ER-002", Title: "SAP login after repeated failures", Severity: "high", Tactic: "Credential Access", TechniqueID: "T1110.001", Technique: "Password Guessing",
		What:    "An address that was refused five or more times then logged in to SAP within 30 minutes.",
		Why:     "A guessed password looks exactly like this.",
		Check:   []string{"Ask the user's owner whether they logged in from that address.", "Read what the user did next: tables read, downloads, users created."},
		Contain: []string{"End the user's sessions (SM04) and lock the user (SU01).", "Block the address."},
		Benign:  "A person who mistyped their password several times."},
		Kind: siemSequence, Source: "sap", Window: 5, Threshold: 5, lookback: 30 * time.Minute, DefaultOn: true, login: sapLogins,
		pipeline: ` |~ "^event=sap_(rfc_)?logon(_failed)? "`,
		Logic:    "5 or more refused logins from one address, then a login from it, within 30 minutes (agent 0.24.0 or newer)"},
	{SiemRule: SiemRule{ID: "ER-003", Title: "SAP standard user logged in", Severity: "high", Tactic: "Initial Access", TechniqueID: "T1078.001", Technique: "Default Accounts",
		What:    "One of the users every SAP system is delivered with (SAP*, DDIC, EARLYWATCH, SAPCPIC or TMSADM) logged in at a screen.",
		Why:     "Their names, and often their first passwords, are known to everyone, and SAP* and DDIC may do almost anything.",
		Check:   []string{"Ask the SAP administrators whether an upgrade or a transport needed this user.", "Read the address it came from, and what it did next."},
		Contain: []string{"Lock the user, give it a new password, and check it in every client (report RSUSR003)."},
		Benign:  "An SAP upgrade or support package import by an administrator."},
		Kind: siemThreshold, Source: "sap", Window: 5, Threshold: 1, DefaultOn: true, pipeline: ` |~ ` + quote(`^event=sap_logon .* user="?(SAP\*|DDIC|EARLYWATCH|SAPCPIC|TMSADM)[" ]`),
		Logic: "A dialog login of SAP*, DDIC, EARLYWATCH, SAPCPIC or TMSADM (agent 0.24.0 or newer)"},
	{SiemRule: SiemRule{ID: "ER-004", Title: "SAP user created by a new hand", Severity: "medium", Tactic: "Persistence", TechniqueID: "T1136", Technique: "Create Account",
		What:    "Someone who had created no SAP user on this server in the last 7 days created one.",
		Why:     "A user of their own is how an intruder keeps the way into SAP open after the stolen password is changed.",
		Check:   []string{"Ask whoever made the user (the user field) whether they meant to; target is the new user.", "Read the new user's roles and profiles (SU01): SAP_ALL is a reason to act now."},
		Contain: []string{"Lock the new user.", "Treat the account that created it as stolen until its owner confirms."},
		Benign:  "A new colleague in the team that manages users."},
		Kind: siemNewValue, Source: "sap", Window: 10, Threshold: 1, DefaultOn: true, pipeline: ` |~ "^event=sap_user_created "`, valuePattern: windowsUser,
		Logic: "A user created by an account that created none on the server in the last 7 days (after 7 days of learning, agent 0.24.0 or newer)"},
	{SiemRule: SiemRule{ID: "ER-005", Title: "SAP tables read over RFC by a new user", Severity: "high", Tactic: "Collection", TechniqueID: "T1213", Technique: "Data from Information Repositories",
		What:    "A user read SAP tables directly over RFC, and had not on this server in the last 7 days.",
		Why:     "Reading whole tables from outside is the quickest way to take customers, salaries, bank details or password hashes out of SAP, past every check in its screens.",
		Check:   []string{"Read the tables in the samples (target): USR02 holds password hashes, PA0008 salaries, LFBK and KNBK bank accounts.", "Find which machine the calls came from, and what runs there."},
		Contain: []string{"Lock the user and end its RFC connections.", "Take S_TABU_DIS and S_TABU_NAM away from users that do not need them, and limit RFC_READ_TABLE."},
		Benign:  "A new report or interface that reads tables this way. Agree on its tables and close as benign."},
		Kind: siemNewValue, Source: "sap", Window: 10, Threshold: 1, DefaultOn: true, pipeline: ` |~ "^event=sap_rfc_table_read "`, valuePattern: windowsUser,
		Logic: "Generic table access over RFC by a user that made none on the server in the last 7 days (after 7 days of learning, agent 0.24.0 or newer)"},
	{SiemRule: SiemRule{ID: "ER-006", Title: "Value changed in the SAP debugger", Severity: "high", Tactic: "Impact", TechniqueID: "T1565", Technique: "Data Manipulation",
		What:    "Someone changed a value while a program was stopped in the ABAP debugger.",
		Why:     "This walks past authorization checks and leaves the business document looking normal. It should not happen in a production system.",
		Check:   []string{"Is this a production system? If not, this is a developer's daily work.", "Read the program in the samples, and which documents the user changed in those minutes."},
		Contain: []string{"Take the right to change in the debugger (S_DEVELOP, activity 02, object type DEBUG) away in production.", "Have the changed documents checked by their owner."},
		Benign:  "A developer in a development system. Suppress the rule for those servers."},
		Kind: siemThreshold, Source: "sap", Window: 5, Threshold: 1, DefaultOn: true, pipeline: ` |~ "^event=sap_debug_change "`,
		Logic: "A field value changed in the ABAP debugger (agent 0.24.0 or newer)"},
	{SiemRule: SiemRule{ID: "ER-007", Title: "SAP audit changed or system opened for changes", Severity: "high", Tactic: "Defense Evasion", TechniqueID: "T1562", Technique: "Impair Defenses",
		What:    "The settings of SAP's Security Audit Log were changed, or the system or a client was opened for changes.",
		Why:     "Intruders stop the record before they start, and open a closed production system to change its programs.",
		Check:   []string{"Find who did it (the user field), and whether a change was planned.", "Read the current settings in RSAU_CONFIG (or SM19) and SCC4."},
		Contain: []string{"Set the audit and the client back as they were.", "Treat the account that made the change as stolen until its owner confirms."},
		Benign:  "An administrator changing the audit filters, or a planned emergency change."},
		Kind: siemThreshold, Source: "sap", Window: 5, Threshold: 1, DefaultOn: true, pipeline: ` |~ "^event=sap_(audit_changed|system_opened) "`,
		Logic: "A change of the Security Audit Log's settings, or of the system's or a client's changeability (agent 0.24.0 or newer)"},
	{SiemRule: SiemRule{ID: "ER-008", Title: "SAP HANA audit switched off or changed", Severity: "high", Tactic: "Defense Evasion", TechniqueID: "T1562", Technique: "Impair Defenses",
		What:    "An audit policy of a SAP HANA database was dropped, disabled or changed. The line comes from HANA's own audit trail in the host's system log.",
		Why:     "HANA keeps the data under SAP. Whoever works on the database directly wants its record gone first.",
		Check:   []string{"Read the user and the client address in the line, and ask the database administrators.", "Compare the policies that are left with the ones you had (AUDIT_POLICIES)."},
		Contain: []string{"Switch the policies back on.", "Change the password of the user that did it, and of SYSTEM."},
		Benign:  "A database administrator changing the policies on purpose."},
		Kind: siemThreshold, Source: "hosts", Window: 5, Threshold: 1, DefaultOn: true,
		pipeline: ` |~ ` + quote(`(?i);(?:drop|alter|disable) audit polic(?:y|ies);`) + ` |~ "(?i);successful;"`,
		Logic:    "DROP, ALTER or DISABLE AUDIT POLICY in HANA's audit trail, when HANA writes it to syslog"},
	{SiemRule: SiemRule{ID: "SD-001", Title: "New database user active", Severity: "medium", Tactic: "Persistence", TechniqueID: "T1078", Technique: "Valid Accounts",
		What:    "A database user that had no session on this server in the last 7 days is running queries.",
		Why:     "A user created by an attacker, or credentials used from somewhere new, show up as a new name in the server's sessions.",
		Check:   []string{"Find who created the user (the server's role list and audit log).", "See which addresses its sessions came from, and what else those machines did."},
		Contain: []string{"Disable the user and rotate the passwords of the accounts it could reach."},
		Benign:  "A new service or a new team member's account."},
		Kind: siemNewValue, Source: "databases", Window: 10, Threshold: 1, DefaultOn: true, valueField: "user",
		Logic: "A session of a database user not seen on the server in the last 7 days (after 7 days of learning; SQL Server logins from agent 0.24.0)"},
	{SiemRule: SiemRule{ID: "SD-002", Title: "Database used to run system commands or write files", Severity: "critical", Tactic: "Execution", TechniqueID: "T1059", Technique: "Command and Scripting Interpreter",
		What:    "A statement on this server runs programs or writes files through the database: xp_cmdshell or OLE automation (SQL Server), COPY … PROGRAM or lo_export (PostgreSQL), INTO OUTFILE or a sys_exec function (MySQL).",
		Why:     "Whoever can do this has left the database and works on the server under it. Applications almost never need it.",
		Check:   []string{"Read the statement in the samples and find which user ran it (Databases › the server › Activity).", "Check whether SQL Server's xp_cmdshell was switched on recently, and by whom.", "Look at the server's own signals: new programs, new files, new connections."},
		Contain: []string{"Disable the database user and end its sessions.", "Switch xp_cmdshell and OLE automation off, and take pg_execute_server_program or FILE away from the user.", "Treat the server under the database as compromised until its programs and files are checked."},
		Benign:  "An old maintenance or export job that works this way. Move it off the database, or close as benign with a suppression."},
		Kind: siemThreshold, Source: "databases", Window: 5, Threshold: 1, DefaultOn: true,
		pipeline: ` |= "querytext=" |~ ` + quote(`(?i)(\bxp_cmdshell\b|\bsp_oacreate\b|\bcopy\b.*\b(?:to|from)\s+program\b|\binto\s+(?:out|dump)file\b|\blo_export\s*\(|\bsys_(?:exec|eval)\s*\()`),
		Logic:    "A statement with xp_cmdshell, sp_OACreate, COPY … PROGRAM, lo_export, INTO OUTFILE or sys_exec"},
	{SiemRule: SiemRule{ID: "SD-003", Title: "New dump tool reading a database", Severity: "high", Tactic: "Collection", TechniqueID: "T1005", Technique: "Data from Local System",
		What:    "A tool that copies whole databases out (pg_dump, pg_basebackup, mysqldump, bcp and others) opened a session on a server where it had not in the last 7 days.",
		Why:     "Taking everything at once is the fastest way to steal a database, and the usual step before ransomware encrypts it.",
		Check:   []string{"Read the user and the client address of the session.", "Ask whoever runs this server's backups whether they changed something.", "Look at how much the server sent at that time (Databases › the server)."},
		Contain: []string{"End the session and disable the user it came with.", "Limit which addresses may open sessions with accounts that can read everything."},
		Benign:  "A new backup job, or a developer copying a test database."},
		Kind: siemNewValue, Source: "databases", Window: 10, Threshold: 1, DefaultOn: true, valueIs: valueProgram,
		pipeline:     ` |~ ` + quote(`(?i)\bapp="?(?:pg_dump|pg_dumpall|pg_basebackup|mysqldump|mysqlpump|mydumper|bcp|sqlpackage|expdp)`),
		valuePattern: regexp.MustCompile(`(?i)\bapp="?(pg_dumpall|pg_dump|pg_basebackup|mysqldump|mysqlpump|mydumper|bcp|sqlpackage|expdp)`),
		Logic:        "A session of a dump tool not seen on the server in the last 7 days (after 7 days of learning; MySQL and SQL Server from agent 0.24.0)"},
	{SiemRule: SiemRule{ID: "SN-001", Title: "Workload reaches the private network for the first time", Severity: "medium", Tactic: "Lateral Movement", TechniqueID: "T1021", Technique: "Remote Services",
		What:    "A workload opened connections to a private address outside the cluster, and had opened none in the last 7 days.",
		Why:     "Behind a cluster sit the systems worth stealing from: on-premise databases, ERP, file servers. An intruder in a web application looks for them next, over connections the application never made before.",
		Check:   []string{"Was the workload released or reconfigured just before (Deployments)?", "Read the workload's other signals: a shell, a tool or a web shell request before this makes it urgent.", "Find the address in the firewall or VPN log for the same minutes: which system was reached, on which port?"},
		Contain: []string{"Block the workload's egress to private addresses with a network policy.", "Tell the owners of the system it reached, and rotate the credentials the workload holds for it."},
		Benign:  "A release that added a dependency on a database or service outside the cluster."},
		Kind: siemNewValue, Source: "network", Window: 10, Threshold: 1, DefaultOn: true, valueIs: valueDestination, remote: "unresolved",
		Logic: "A connection to a private address outside the cluster from a workload that opened none in the last 7 days (after 7 days of learning)"},
	{SiemRule: SiemRule{ID: "SN-002", Title: "Workload reaches the internet for the first time", Severity: "low", Tactic: "Command and Control", TechniqueID: "T1071", Technique: "Application Layer Protocol",
		What:    "A workload opened connections to an internet address, and had opened none in the last 7 days.",
		Why:     "A payload has to call home for orders and to send data out; a workload that never used the internet and now does is worth a look.",
		Check:   []string{"Was the workload released or reconfigured just before (Deployments)?", "Read the workload's other signals for the same hour.", "Compare how much it sent and received (Network › Flows)."},
		Contain: []string{"Block the workload's egress to the internet with a network policy."},
		Benign:  "A release that calls a new external API, or a library that checks for updates."},
		Kind: siemNewValue, Source: "network", Window: 10, Threshold: 1, DefaultOn: true, valueIs: valueDestination, remote: "external",
		Logic: "A connection to an internet address from a workload that opened none in the last 7 days (after 7 days of learning)"},
	{SiemRule: SiemRule{ID: "SN-003", Title: "Workload sends far more data out than ever before", Severity: "high", Tactic: "Exfiltration", TechniqueID: "T1048", Technique: "Exfiltration Over Alternative Protocol",
		What:    "A workload sent at least 1 GiB out of the cluster in half an hour, and at least five times what it sent in any half hour of the week before.",
		Why:     "Stolen data has to leave. Whatever way an intruder came in, a database dump or an archive of files shows as a workload that suddenly uploads far more than its work needs.",
		Check:   []string{"Was an export, a backup or a migration started at that time?", "See where it went and how much is still going (Network › Flows, filtered by the workload).", "Read the workload's and its databases' other signals of the last day: a new database user, a shell, a script in a web folder."},
		Contain: []string{"Block the workload's egress with a network policy while you look.", "Keep the pod and its logs: they say which files or tables were read.", "Tell whoever is responsible for personal data early: a leak often has a legal deadline."},
		Benign:  "A first backup to a bucket outside the cluster, a data migration, or a new export."},
		Kind: siemVolume, Source: "network", Window: 30, Threshold: 1, DefaultOn: true,
		Logic: "At least 1 GiB sent out of the cluster in 30 minutes by a workload, and 5 times its busiest 30 minutes of the week before (after 7 days of learning)"},
	{SiemRule: SiemRule{ID: "SC-001", Title: "Azure access that can change everything was granted", Severity: "high", Tactic: "Persistence", TechniqueID: "T1098.003", Technique: "Account Manipulation: Additional Cloud Roles",
		What:    "Someone was made Owner, Contributor, User Access Administrator or Role Based Access Control Administrator of a resource you monitor, or of the resource group or subscription around it.",
		Why:     "An intruder with one cloud account gives another one the same power, so that losing the first does not end the visit.",
		Check:   []string{"Ask the account in the samples whether it made this change, over another channel than its own mail.", "In Azure, open Access control (IAM) of the resource and find who received the role.", "Look at what the receiver did since (Activity log, filtered by its name)."},
		Contain: []string{"Remove the role assignment.", "Revoke the sessions and reset the sign-in of the account that granted it, and require a second factor."},
		Benign:  "A new colleague or a deployment pipeline being set up."},
		Kind: siemThreshold, Source: siemAzureSource, Window: 15, Threshold: 1, DefaultOn: true,
		Logic: "A role assignment of Owner, Contributor, User Access Administrator or RBAC Administrator that succeeded, or one whose role Azure does not name"},
	{SiemRule: SiemRule{ID: "SC-002", Title: "Command run on a virtual machine through Azure", Severity: "high", Tactic: "Execution", TechniqueID: "T1651", Technique: "Cloud Administration Command",
		What:    "Someone used Azure's Run Command on a virtual machine you monitor. The command runs as SYSTEM or root, without a login on the machine.",
		Why:     "It is the shortest way from a stolen cloud account into a server and the network behind it, and the machine's own login log shows nothing.",
		Check:   []string{"Ask the account in the samples whether it ran a command, and which.", "Read the machine's own signals and new programs for the same minutes.", "See which systems the machine can reach: on-premise databases, ERP, file servers."},
		Contain: []string{"Isolate the machine with its network security group.", "Revoke the account's sessions and take the virtual machine roles away from it.", "Rotate the passwords and keys kept on the machine."},
		Benign:  "An administrator repairing a machine that no longer accepts logins, or a patching job."},
		Kind: siemThreshold, Source: siemAzureSource, Window: 15, Threshold: 1, DefaultOn: true,
		Logic: "A Run Command on a virtual machine that succeeded"},
	{SiemRule: SiemRule{ID: "SC-003", Title: "Azure keys or deployment passwords read by a new account", Severity: "medium", Tactic: "Credential Access", TechniqueID: "T1552", Technique: "Unsecured Credentials",
		What:    "An account that had not done so in the last 7 days read an App Service's settings or publish profile, or the keys of a storage account, cache, Cosmos DB, Service Bus or Event Hubs.",
		Why:     "App settings hold the connection strings of the databases behind a web application, and a publish profile lets its holder upload files to it.",
		Check:   []string{"Ask the account in the samples what it needed the keys for.", "Look for other accounts and resources touched from the same address.", "Check the databases named in the app's settings for new users and new client addresses."},
		Contain: []string{"Rotate the keys and the connection strings that were read.", "Turn basic publishing credentials off and move secrets to a key vault with managed identities."},
		Benign:  "A team member opening the app's Configuration page for the first time in a week."},
		Kind: siemNewValue, Source: siemAzureSource, Window: 15, Threshold: 1, DefaultOn: true,
		Logic: "Settings, a publish profile or keys of a resource read by an account that had not in the last 7 days (after 7 days of learning)"},
	{SiemRule: SiemRule{ID: "SC-004", Title: "Azure database opened to more addresses", Severity: "medium", Tactic: "Defense Evasion", TechniqueID: "T1562.007", Technique: "Impair Defenses: Disable or Modify Cloud Firewall",
		What:    "A firewall rule was added to, or changed on, an Azure SQL, PostgreSQL, MySQL or MariaDB server that you monitor. The samples name the addresses when Azure tells them.",
		Why:     "With a stolen password and an open firewall a database can be copied from anywhere, without touching the application.",
		Check:   []string{"Read the addresses: one office address is usual, 0.0.0.0 to 255.255.255.255 is everyone.", "Ask the account in the samples why it was needed.", "Look at the server's new users and sessions since."},
		Contain: []string{"Delete the firewall rule and use a private endpoint.", "Rotate the passwords of the accounts that can log in from outside."},
		Benign:  "A developer opening their own address, or the portal adding it for the query editor."},
		Kind: siemThreshold, Source: siemAzureSource, Window: 15, Threshold: 1, DefaultOn: true,
		Logic: "A firewall rule written on a database server"},
	{SiemRule: SiemRule{ID: "SC-005", Title: "Azure logging switched off", Severity: "high", Tactic: "Defense Evasion", TechniqueID: "T1562.008", Technique: "Impair Defenses: Disable or Modify Cloud Logs",
		What:    "A diagnostic setting, activity log alert, Log Analytics workspace or flow log was deleted on or around a resource you monitor.",
		Why:     "Without these logs what follows leaves no trace, which is why an intruder removes them first.",
		Check:   []string{"Ask the account in the samples whether it removed the logs.", "Look at everything that account did in the hour before and after."},
		Contain: []string{"Put the setting back, and send logs to a subscription this account cannot change.", "Revoke the account's sessions."},
		Benign:  "Logs moved to another workspace to save cost, or a resource being taken down."},
		Kind: siemThreshold, Source: siemAzureSource, Window: 15, Threshold: 1, DefaultOn: true,
		Logic: "A diagnostic setting, activity log alert, Log Analytics workspace or flow log deleted"},
	{SiemRule: SiemRule{ID: "SC-006", Title: "Azure account got in after repeated refusals", Severity: "high", Tactic: "Credential Access", TechniqueID: "T1110", Technique: "Brute Force",
		What:    "An account signed in to Azure from an address where it had just been refused 5 times or more: a wrong password, a locked account, or a second factor that was denied or not answered.",
		Why:     "It is how a guessed password looks, and how someone looks who approves a prompt on their phone to make it stop.",
		Check:   []string{"Ask the person whether it was them, by phone and not by mail.", "Look at the address and the country in the samples.", "Read what the account did in Azure since: roles, keys, commands on machines."},
		Contain: []string{"Revoke the account's sessions and reset its password.", "Ask for a second factor that shows a number to type, or a passkey."},
		Benign:  "Someone back from leave who had forgotten their password."},
		Kind: siemThreshold, Source: siemSignInSource, Window: 15, Threshold: 1, DefaultOn: true,
		Logic: "5 or more refusals and then a sign-in to Azure, same account and address, in 15 minutes (needs Entra ID's sign-in log in a Log Analytics workspace that Artemis's Azure account can read)"},
	{SiemRule: SiemRule{ID: "SC-007", Title: "Azure sign-in from a new country", Severity: "medium", Tactic: "Initial Access", TechniqueID: "T1078.004", Technique: "Valid Accounts: Cloud Accounts",
		What:    "Someone, or an application with its own secret, signed in to Azure from a country nobody had signed in from in the last 7 days.",
		Why:     "A stolen password or secret is used from where the thief is, not from where your people and pipelines are.",
		Check:   []string{"Ask the person whether they are travelling or use a VPN.", "For an application, find where its secret is kept and which of your systems runs in that country.", "Read what the account did in Azure since."},
		Contain: []string{"Revoke the account's sessions, or replace the application's secret.", "Limit sign-ins to Azure to known countries with a Conditional Access policy."},
		Benign:  "A colleague on a trip, a new VPN exit, or a build service that moved to another region."},
		Kind: siemNewValue, Source: siemSignInSource, Window: 15, Threshold: 1, DefaultOn: true, valueIs: valueCountry,
		Logic: "A sign-in to Azure from a country not seen in the last 7 days, after 7 days of learning (needs Entra ID's sign-in log in a Log Analytics workspace that Artemis's Azure account can read)"},
	{SiemRule: SiemRule{ID: "SC-008", Title: "Risky sign-in to Azure went through", Severity: "high", Tactic: "Initial Access", TechniqueID: "T1078.004", Technique: "Valid Accounts: Cloud Accounts",
		What:    "Entra ID rated a sign-in to Azure as medium or high risk, and nothing stopped it.",
		Why:     "Microsoft knows addresses and stolen passwords that you cannot see. A risky sign-in to the console that controls your servers should not just pass.",
		Check:   []string{"Open the sign-in in Entra ID and read which risk was found.", "Ask the person whether it was them.", "Read what the account did in Azure since."},
		Contain: []string{"Confirm the user as compromised in Entra ID, which ends its sessions, and reset its password.", "Block risky sign-ins to Azure with a Conditional Access policy."},
		Benign:  "A colleague on a new device behind an anonymous VPN."},
		Kind: siemThreshold, Source: siemSignInSource, Window: 15, Threshold: 1, DefaultOn: true,
		Logic: "A sign-in to Azure that Entra ID gave medium or high risk; it rates them with a P2 licence only (needs Entra ID's sign-in log in a Log Analytics workspace that Artemis's Azure account can read)"},
	{SiemRule: SiemRule{ID: "SC-009", Title: "Azure sign-in approved with a device code by a new account", Severity: "medium", Tactic: "Credential Access", TechniqueID: "T1528", Technique: "Steal Application Access Token",
		What:    "An account that had not done so in the last 7 days signed in to Azure by typing a code on Microsoft's page, which approves a program running somewhere else.",
		Why:     "Attackers send people such a code in a chat or mail. The password and second factor are typed on the real page, and the attacker's program receives the access.",
		Check:   []string{"Ask the person whether they started the sign-in themselves, and on which machine.", "Compare the address in the samples with where that machine is.", "Read what the account did in Azure since."},
		Contain: []string{"Revoke the account's sessions; a new password alone does not end them.", "Block the device code flow with a Conditional Access policy for everyone who does not need it."},
		Benign:  "An engineer using the Azure command line on a server without a browser."},
		Kind: siemNewValue, Source: siemSignInSource, Window: 15, Threshold: 1, DefaultOn: true,
		Logic: "A device code sign-in to Azure by an account that had none in the last 7 days, after 7 days of learning (needs Entra ID's sign-in log in a Log Analytics workspace that Artemis's Azure account can read)"},
	{SiemRule: SiemRule{ID: "SA-001", Title: "Burst of failed logins in an application", Severity: "medium", Tactic: "Credential Access", TechniqueID: "T1110", Technique: "Brute Force",
		What:    "An application logged 50 or more failed logins within 10 minutes.",
		Why:     "Password guessing or credential stuffing against the application's own login.",
		Check:   []string{"Read the user names and addresses in the samples.", "Check whether the failures come from one address or many."},
		Contain: []string{"Rate-limit or block the addresses at the gateway.", "Lock the accounts under attack."},
		Benign:  "A client with a wrong password retrying in a loop."},
		Kind: siemThreshold, Source: "app_logs", Window: 10, Threshold: 50,
		pipeline: ` |~ "(?i)(login failed|failed login|authentication failed|invalid (username|password|credentials)|bad credentials)"`,
		Logic:    "50 or more failed-login lines from one workload in 10 minutes (off until a workspace turns it on)"},
	{SiemRule: SiemRule{ID: "SA-002", Title: "Attack payloads in web requests", Severity: "medium", Tactic: "Initial Access", TechniqueID: "T1190", Technique: "Exploit Public-Facing Application",
		What:    "A workload's access log shows ten or more requests carrying path traversal, SQL injection, script injection or Log4Shell payloads within 10 minutes.",
		Why:     "Someone is trying exploits against the application; a successful one is often followed by a runtime detection.",
		Check:   []string{"Read the requests and their response codes: did any succeed (2xx)?", "Check the workload's runtime signals for the same hour."},
		Contain: []string{"Block the addresses at the gateway.", "Patch the endpoint if a request succeeded."},
		Benign:  "A security scan the team runs on purpose."},
		Kind: siemThreshold, Source: "app_logs", Window: 10, Threshold: 10,
		pipeline: ` |~ "(?i)\"(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS) [^\"]*(\\.\\./|%2e%2e|\\$\\{jndi:|%24%7bjndi|/etc/passwd|union(\\s|\\+|%20)+select|<script|%3cscript)"`,
		Logic:    "10 or more requests with attack payloads in one workload's access log in 10 minutes (off until a workspace turns it on)"},
	{SiemRule: SiemRule{ID: "SA-003", Title: "Web scanner probing", Severity: "low", Tactic: "Reconnaissance", TechniqueID: "T1595.003", Technique: "Wordlist Scanning",
		What:    "A workload's access log shows 20 or more requests for well-known secret or admin paths (/.env, /.git/, /wp-admin, /phpmyadmin …) within 10 minutes.",
		Why:     "Scanners look for files left on web servers; most of it is internet noise, but it shows what is reachable.",
		Check:   []string{"Check that none of the requests got a 200."},
		Contain: []string{"Block the addresses if they keep coming back."},
		Benign:  "Internet background noise against any public address."},
		Kind: siemThreshold, Source: "app_logs", Window: 10, Threshold: 20,
		pipeline: ` |~ "(?i)\"(GET|POST|HEAD) [^\" ]*/(\\.env|\\.git/|wp-admin|wp-login|phpmyadmin|\\.aws/|actuator/env|server-status)"`,
		Logic:    "20 or more requests for well-known secret or admin paths in one workload's access log in 10 minutes (off until a workspace turns it on)"},
	{SiemRule: SiemRule{ID: "SA-004", Title: "Request to a possible web shell", Severity: "high", Tactic: "Persistence", TechniqueID: "T1505.003", Technique: "Server Software Component: Web Shell",
		What:    "A workload answered a request for a script inside an upload or picture folder, for a file named like a known web shell, or with a system command in its parameters.",
		Why:     "A web shell is a small script an attacker leaves in a web application to run commands through the browser. It is how a break-in on one application turns into a way into the network behind it.",
		Check:   webShellSteps.check,
		Contain: webShellSteps.contain,
		Benign:  "An application that keeps its own scripts in a folder with one of those names."},
		Kind: siemThreshold, Source: "app_logs", Window: 5, Threshold: 1, pipeline: " |~ " + quote(webShellRequest),
		Logic: "An answered (2xx) request for a script in an upload or picture folder, for a known web shell's name, or with a system command as a parameter (off until a workspace turns it on)"},
}

func init() {
	for i := range siemBuiltinRules {
		siemBuiltinRules[i].BuiltIn = true
	}
}

// SiemBuiltinRules are the built-in detection rules.
func SiemBuiltinRules() []SiemDetectionRule {
	return append([]SiemDetectionRule{}, siemBuiltinRules...)
}

func siemBuiltinRuleOf(id string) (SiemDetectionRule, bool) {
	for _, r := range siemBuiltinRules {
		if r.ID == id {
			return r, true
		}
	}
	return SiemDetectionRule{}, false
}

// --- Custom rules ---

// ErrInvalidSiemRule is a custom rule the checks refuse; its text says why.
var ErrInvalidSiemRule = errors.New("artemis: invalid rule")

func invalidRule(format string, args ...any) error {
	return fmt.Errorf("%w: %s", ErrInvalidSiemRule, fmt.Sprintf(format, args...))
}

var (
	siemWindows    = []int{5, 10, 15, 30, 60}
	siemTactics    = []string{"Reconnaissance", "Initial Access", "Execution", "Persistence", "Privilege Escalation", "Defense Evasion", "Credential Access", "Discovery", "Lateral Movement", "Collection", "Command and Control", "Exfiltration", "Impact"}
	siemTechnique  = regexp.MustCompile(`^T\d{4}(\.\d{3})?$`)
	siemCustomID   = regexp.MustCompile(`^CR-[0-9]{1,4}$`)
	siemMaxCustom  = 50
	siemTitleLimit = 120
)

// Normalize checks a custom rule from the editor and fills what follows from
// its source. Custom rules count matching lines (threshold).
func (r *SiemDetectionRule) Normalize() error {
	r.Title = strings.TrimSpace(r.Title)
	r.Query = strings.TrimSpace(r.Query)
	r.What = strings.TrimSpace(r.What)
	r.Tactic = strings.TrimSpace(r.Tactic)
	r.TechniqueID = strings.ToUpper(strings.TrimSpace(r.TechniqueID))
	r.Technique = strings.TrimSpace(r.Technique)
	if l := len([]rune(r.Title)); l < 3 || l > siemTitleLimit {
		return invalidRule("the title needs 3 to %d characters", siemTitleLimit)
	}
	if _, ok := siemSeverities[r.Severity]; !ok {
		return invalidRule("unknown severity")
	}
	src, ok := siemSourceOf(r.Source)
	if !ok || !src.Custom {
		return invalidRule("unknown source")
	}
	if r.Query == "" {
		return invalidRule("the search is empty: a rule needs at least one term")
	}
	q, err := ParseSearch(r.Query)
	if err != nil {
		return invalidRule("the search cannot be read")
	}
	if len(q.Terms)+len(q.Text) == 0 {
		return invalidRule("the search is empty: a rule needs at least one term")
	}
	if _, _, err := LogQueryParts(q); err != nil {
		return invalidRule("the search cannot be used in a rule")
	}
	if !containsInt(siemWindows, r.Window) {
		return invalidRule("the window is 5, 10, 15, 30 or 60 minutes")
	}
	if r.Threshold < 1 || r.Threshold > 100000 {
		return invalidRule("the threshold is between 1 and 100000")
	}
	if r.Tactic != "" && !oneOf(r.Tactic, siemTactics) {
		return invalidRule("unknown tactic")
	}
	if r.TechniqueID != "" && !siemTechnique.MatchString(r.TechniqueID) {
		return invalidRule("a technique id looks like T1110 or T1110.001")
	}
	if len([]rune(r.Technique)) > 120 || len([]rune(r.What)) > 1000 {
		return invalidRule("the technique name or the description is too long")
	}
	r.Kind, r.BuiltIn, r.DefaultOn = siemThreshold, false, true
	// A custom rule explains itself in What only; the rest is the built-in rules'.
	r.Why, r.Benign, r.Check, r.Contain = "", "", []string{}, []string{}
	r.Logic = fmt.Sprintf("%d or more matching lines per %s in %d minutes", r.Threshold, src.Scope, r.Window)
	return nil
}

// --- Where a rule reads ---

// siemScope narrows a read to one workspace; the zero scope reads every cluster.
type siemScope struct {
	Cluster, Project string
	// Namespaces stand in for the project on sources without its label.
	Namespaces []string
}

func (s siemScope) all() bool { return s.Cluster == "" }

// streamQuery is a rule's stream selector and pipeline within a scope; extra
// matchers narrow it further (one target's lines).
func (r *SiemDetectionRule) streamQuery(scope siemScope, extra ...string) (string, error) {
	src, ok := siemSourceOf(r.Source)
	if !ok || src.selector == "" {
		return "", invalidRule("the source cannot be read as lines")
	}
	parts := []string{}
	if !scope.all() {
		parts = append(parts, "cluster="+quote(scope.Cluster))
		switch {
		case src.project:
			parts = append(parts, "project="+quote(scope.Project))
		case len(scope.Namespaces) > 0:
			quoted := make([]string, len(scope.Namespaces))
			for i, ns := range scope.Namespaces {
				quoted[i] = regexp.QuoteMeta(ns)
			}
			sort.Strings(quoted)
			parts = append(parts, "namespace=~"+quote(strings.Join(quoted, "|")))
		default:
			return "", errNoScope
		}
	}
	parts = append(parts, src.selector)
	parts = append(parts, extra...)
	pipeline := src.filter + r.pipeline
	if r.Query != "" {
		q, err := ParseSearch(r.Query)
		if err != nil {
			return "", invalidRule("the search cannot be read")
		}
		matchers, pipe, err := LogQueryParts(q)
		if err != nil {
			return "", invalidRule("the search cannot be used in a rule")
		}
		parts = append(parts, matchers...)
		pipeline += pipe
	}
	return "{" + strings.Join(parts, ", ") + "}" + pipeline, nil
}

// ErrSiemNoScope: a workspace without namespaces has nothing to read.
var ErrSiemNoScope = errors.New("artemis: the workspace has no namespaces yet")

var errNoScope = ErrSiemNoScope

// groupLabels are the labels a count is split by, so a signal lands on its
// workload, host or database server.
func (s SiemSource) groupLabels() []string {
	out := []string{"cluster"}
	if s.project {
		out = append(out, "project")
	}
	switch s.Scope {
	case "host":
		return append(out, "node")
	case "database":
		return append(out, "namespace", "instance")
	}
	return append(out, "namespace", "pod")
}

// readLabels are the labels a reader of the source's values groups by: a
// database's also say which kind of line it was.
func (s SiemSource) readLabels() []string {
	if s.Scope == "database" {
		return append(s.groupLabels(), "op")
	}
	return s.groupLabels()
}

// siemSessions marks what a server's `session` lines taught. Agents before
// 0.24.0 did not write them, so what they name is learned on its own: a
// server watched for months would otherwise report every login the day its
// agent is updated.
const siemSessions = "#sessions"

// seenScope is where a value read from a line with these labels is learned.
func (s SiemSource) seenScope(t siemTarget, labels map[string]string) string {
	if s.Scope == "database" && labels["op"] == "session" {
		return t.scopeKey() + siemSessions
	}
	return t.scopeKey()
}

// siemTarget is what a signal is about.
type siemTarget struct {
	Cluster, Project, Namespace, Workload, Node string
}

// targetOf reads a target from a series' or a stream's labels.
func (s SiemSource) targetOf(labels map[string]string) (siemTarget, bool) {
	t := siemTarget{Cluster: labels["cluster"], Project: labels["project"]}
	if !ValidLabel(t.Cluster) {
		return t, false
	}
	switch s.Scope {
	case "host":
		t.Node = labels["node"]
		t.Workload = t.Node
	case "database":
		t.Namespace = labels["namespace"]
		t.Workload = databaseServer(labels["instance"])
	default:
		t.Namespace = labels["namespace"]
		t.Workload = podWorkloadName(labels["pod"])
		t.Node = labels["node"]
	}
	if t.Workload == "" || !ValidLabel(t.Workload) || (t.Namespace != "" && !ValidLabel(t.Namespace)) {
		return t, false
	}
	return t, true
}

var instanceHost = regexp.MustCompile(`^[a-z]+://(?:[^@/]*@)?([^:/?]+)`)

// databaseServer is the server name of an instance address: the host's first
// label (tso-db-dev of postgresql://tso-db-dev.postgres.example.com:5432/app).
func databaseServer(instance string) string {
	m := instanceHost.FindStringSubmatch(instance)
	if m == nil {
		if ValidLabel(instance) && len(instance) <= 63 {
			return instance
		}
		return ""
	}
	host := m[1]
	if i := strings.IndexByte(host, '.'); i > 0 && !strings.ContainsAny(host[:i], "0123456789") {
		host = host[:i]
	}
	return host
}

// --- What a line tells about its source ---

var (
	lineIPv4 = regexp.MustCompile(`\b(?:\d{1,3}\.){3}\d{1,3}\b`)
	// A Windows account loses its domain: CORP\ana on one machine is ana on the next.
	lineUser  = regexp.MustCompile(`(?i)\b(?:user(?:name)?|login|account)["']?\s*[=:]\s*["']?(?:[A-Za-z0-9._-]{1,64}\\{1,2})?([A-Za-z0-9._@$-]{1,64})`)
	linePath  = regexp.MustCompile(`"(?:GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS) (/[^ "?]{0,200})`)
	siemLineN = 500
)

// lineEntities are the addresses, users and paths a line names.
func lineEntities(line string) (ips, users, paths []string) {
	ips = lineIPv4.FindAllString(line, 3)
	for _, m := range lineUser.FindAllStringSubmatch(line, 2) {
		users = append(users, m[1])
	}
	if m := sshUser.FindStringSubmatch(line); m != nil {
		users = append(users, m[1])
	}
	for _, m := range linePath.FindAllStringSubmatch(line, 2) {
		paths = append(paths, m[1])
	}
	return ips, users, paths
}

// clipLine cuts a line to n bytes on a character boundary.
func clipLine(line string, n int) string {
	if len(line) <= n {
		return line
	}
	cut := n
	for cut > 0 && (line[cut]&0xC0) == 0x80 {
		cut--
	}
	return line[:cut] + "…"
}
