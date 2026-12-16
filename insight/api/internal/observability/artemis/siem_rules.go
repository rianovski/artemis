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
	{ID: "databases", Label: "Database sessions", Scope: "database", Custom: true, project: true, selector: `source="dbo"`},
	{ID: "threats", Label: "Agent runtime detections", Scope: "workload", selector: `source="artemis-threat"`},
	{ID: "posture", Label: "Configuration checks", Scope: "workload"},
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
	lookback     time.Duration  // correlation and sequence: how far back a window looks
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
		Kind: siemSequence, Source: "hosts", Window: 5, Threshold: 5, lookback: 30 * time.Minute, DefaultOn: true,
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
	{SiemRule: SiemRule{ID: "SD-001", Title: "New database user active", Severity: "medium", Tactic: "Persistence", TechniqueID: "T1078", Technique: "Valid Accounts",
		What:    "A database user that had no session on this server in the last 7 days is running queries.",
		Why:     "A user created by an attacker, or credentials used from somewhere new, show up as a new name in the server's sessions.",
		Check:   []string{"Find who created the user (the server's role list and audit log).", "Read the queries in the samples."},
		Contain: []string{"Disable the user and rotate the passwords of the accounts it could reach."},
		Benign:  "A new service or a new team member's account."},
		Kind: siemNewValue, Source: "databases", Window: 10, Threshold: 1, DefaultOn: true, valueField: "user",
		Logic: "A session of a database user not seen on the server in the last 7 days (after 7 days of learning)"},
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
	lineIPv4  = regexp.MustCompile(`\b(?:\d{1,3}\.){3}\d{1,3}\b`)
	lineUser  = regexp.MustCompile(`(?i)\b(?:user(?:name)?|login|account)["']?\s*[=:]\s*["']?([A-Za-z0-9._@-]{1,64})`)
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
