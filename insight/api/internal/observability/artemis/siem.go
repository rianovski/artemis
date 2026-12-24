package artemis

import (
	"context"
	"errors"
	"fmt"
	"regexp"
	"sort"
	"strings"
	"time"
)

// SIEM phase S0 (docs/OBSERVABILITY_SIEM_PLAN.md): security signals someone
// triages. The agents' runtime detections (rules TD-001..012, one log line
// per workload, rule and binary in ten minutes) are read once a minute into
// observability.observability_siem_signals: one signal per rule and workload,
// joined by every later detection while it is open or under review, or
// counted as suppressed while a closing decision suppresses it. A detection
// after a signal closed without suppression opens a new signal.
//
// Signals are stored by cluster and namespace, like the agent reports them,
// and a workspace sees the ones in its namespaces (artemis_pod_tags), the
// scope the Security page already uses for the same detections.

// SiemRule explains one detection rule: what it saw, why it matters, what to
// check and how to contain it, with its MITRE ATT&CK tactic and technique.
type SiemRule struct {
	ID          string   `json:"id"`
	Title       string   `json:"title"`
	Severity    string   `json:"severity"`
	Tactic      string   `json:"tactic"`
	TechniqueID string   `json:"technique_id"`
	Technique   string   `json:"technique"`
	What        string   `json:"what"`
	Why         string   `json:"why"`
	Check       []string `json:"check"`
	Contain     []string `json:"contain"`
	Benign      string   `json:"benign"`
}

// SiemRules mirrors the agent's rule set (crates/agent/src/threat.rs in the
// agent repository). A rule the agent adds before this list knows it is still
// stored and shown, with its id as title and no explanation.
var SiemRules = []SiemRule{
	{ID: "TD-001", Title: "Interactive shell in a container", Severity: "high", Tactic: "Execution", TechniqueID: "T1609", Technique: "Container Administration Command",
		What:    "A shell started directly by the container runtime with no script to run: someone opened an interactive session, usually with kubectl exec.",
		Why:     "An interactive shell in a running container is how people debug, and also how an attacker with cluster credentials works inside a workload.",
		Check:   []string{"Find who ran kubectl exec into this pod at that time (Kubernetes audit log, or ask the team).", "Look at what ran after the shell in the same pod: other signals on this workload, its logs.", "Confirm the person had a reason to be inside a production container."},
		Contain: []string{"If nobody owns it, revoke the credentials that can exec into this namespace.", "Delete the pod so it restarts from its image, and keep a copy of its logs first."},
		Benign:  "An engineer debugging a pod. Close as benign and name the person in a note."},
	{ID: "TD-002", Title: "Shell started by an application", Severity: "medium", Tactic: "Execution", TechniqueID: "T1059.004", Technique: "Command and Scripting Interpreter: Unix Shell",
		What:    "The application process itself started a shell.",
		Why:     "Applications rarely need a shell; when one appears, the usual causes are command injection or a deserialisation exploit in the application.",
		Check:   []string{"Read the parent binary: is it the application server?", "Look at the application's logs and traces around that time for unusual requests.", "Check the workload's image for critical vulnerabilities (Security › Vulnerabilities)."},
		Contain: []string{"If unexplained, isolate the workload with a network policy and redeploy from a patched image.", "Rotate any secrets the pod could read."},
		Benign:  "Some frameworks and entrypoints run helper scripts through sh. Close as benign with a suppression when the parent is a known launcher."},
	{ID: "TD-003", Title: "Program run from a temporary directory", Severity: "high", Tactic: "Command and Control", TechniqueID: "T1105", Technique: "Ingress Tool Transfer",
		What:    "A program ran from /tmp, /var/tmp, /dev/shm or /run/user.",
		Why:     "Downloaded payloads are dropped and run from writable temporary directories, because images are usually read-only elsewhere.",
		Check:   []string{"Read the binary path: a random name or a known tool's name?", "Check whether the image's own tooling does this (build tools, package managers, language runtimes unpacking themselves).", "Look for a network tool or shell signal on the same workload just before."},
		Contain: []string{"If it is not the image's own tooling, delete the pod and look for how the file arrived.", "Mount temporary directories noexec where the application allows it."},
		Benign:  "Tooling such as yarn, npm or JIT runtimes writes and runs helpers under /tmp. Close as benign with a suppression once the binary is recognised."},
	{ID: "TD-004", Title: "Network tool run in a container", Severity: "medium", Tactic: "Discovery", TechniqueID: "T1046", Technique: "Network Service Discovery",
		What:    "curl, wget, nc, socat, nmap, telnet, tcpdump, ssh or scp ran in a workload that had not run it before.",
		Why:     "Network tools are used to download payloads, scan the cluster's network and move data out.",
		Check:   []string{"Is this tool part of the application's normal work (health checks, scripts)?", "Look at the pod's network flows at that time for new destinations.", "Look for a shell signal on the same workload just before."},
		Contain: []string{"Restrict egress with a network policy.", "Build the image without these tools when the application does not need them."},
		Benign:  "Health checks or startup scripts that call curl. Close as benign with a suppression."},
	{ID: "TD-005", Title: "Package manager run in a container", Severity: "medium", Tactic: "Command and Control", TechniqueID: "T1105", Technique: "Ingress Tool Transfer",
		What:    "apt, yum, dnf, apk, rpm, dpkg, zypper or microdnf ran in a running workload that had not run it before.",
		Why:     "Installing software into a running container drifts it from its image; attackers use package managers to add tools.",
		Check:   []string{"Did someone install a package while debugging (look for TD-001 on the same workload)?", "Compare the running image with the one in the registry."},
		Contain: []string{"Delete the pod so it restarts from its image.", "Install what the application needs at build time, and use images without a package manager."},
		Benign:  "An engineer installing a debugging tool. Close as benign and note who."},
	{ID: "TD-006", Title: "New program in a workload", Severity: "low", Tactic: "Execution", TechniqueID: "T1204", Technique: "User Execution",
		What:    "A program this workload had not run during its learning period ran for the first time.",
		Why:     "A workload usually runs a fixed set of programs; a new one can be a release, or something that should not be there.",
		Check:   []string{"Was there a deployment of this workload around that time (Deployments)?", "Read the binary path and the parent that started it."},
		Contain: []string{"If it is not explained by a release, treat it like TD-003."},
		Benign:  "A new version that runs a new helper. Close as benign; the baseline learns it."},
	{ID: "TD-007", Title: "Program run from memory", Severity: "high", Tactic: "Defense Evasion", TechniqueID: "T1620", Technique: "Reflective Code Loading",
		What:    "A program ran from a memory file or a deleted file, so it exists nowhere on disk.",
		Why:     "Running from memory leaves no file to scan; it is a common way to hide a payload.",
		Check:   []string{"Read the parent binary that started it.", "Look for network tool or temporary directory signals on the same workload before it."},
		Contain: []string{"Delete the pod, keep its logs, and look for how the code arrived.", "Rotate secrets the pod could read."},
		Benign:  "Some runtimes re-execute themselves from memory. Close as benign with a suppression once the parent is recognised."},
	{ID: "TD-008", Title: "Known crypto-miner", Severity: "critical", Tactic: "Impact", TechniqueID: "T1496", Technique: "Resource Hijacking",
		What:    "A program named like a known crypto-miner (xmrig, cpuminer, t-rex and others) ran.",
		Why:     "Miners are the most common payload after a container is compromised; they burn CPU you pay for and show the attacker has code execution.",
		Check:   []string{"Look at the workload's CPU over the last day.", "Find how it arrived: TD-003, TD-004 or TD-002 on the same workload before it.", "Check the image's critical vulnerabilities."},
		Contain: []string{"Delete the pods now and block egress to mining pools.", "Rotate the workload's secrets and patch what let it in before redeploying."},
		Benign:  "Almost never benign. Close as a false positive only when the name collides with a legitimate program."},
	{ID: "TD-009", Title: "Cluster tool run in a container", Severity: "medium", Tactic: "Discovery", TechniqueID: "T1613", Technique: "Container and Resource Discovery",
		What:    "kubectl, helm, crictl, ctr, docker or nerdctl ran inside a workload.",
		Why:     "Cluster tools in an application pod let whoever runs them read and change the cluster with the pod's service account.",
		Check:   []string{"Is this workload a CI runner, operator or deploy job that needs the tool?", "Check what the pod's service account may do."},
		Contain: []string{"Remove the tool from the image and narrow the service account's RBAC.", "If unexplained, delete the pod and rotate the service account token."},
		Benign:  "CI runners and deploy jobs. Close as benign with a suppression."},
	{ID: "TD-010", Title: "Command run by a web server", Severity: "high", Tactic: "Execution", TechniqueID: "T1505.003", Technique: "Server Software Component: Web Shell",
		What:    "A web server or the application it runs started a command that looks around the machine (id, whoami, uname, ps, netstat), directly or through a shell. On a host, any shell or network tool it starts counts too. This web server had not run that command before.",
		Why:     "It is what the first minutes of a web shell or a command injection look like: someone types commands through the web application.",
		Check:   []string{"Read the web server's access log for the same minute: which request ran it, and from which address?", "Look for script files written to its web and upload folders lately.", "Read the other signals of the same workload or host: files read, tools run, new connections."},
		Contain: []string{"Take the web server out of traffic and keep its access log and files.", "Block the address the requests came from.", "Rotate every password and key the application could read, and tell the owners of the systems it reaches."},
		Benign:  "An application that calls a system command as part of its work, seen for the first time after a release."},
	{ID: "TD-011", Title: "File with passwords or keys read by a command", Severity: "high", Tactic: "Credential Access", TechniqueID: "T1552.001", Technique: "Unsecured Credentials: Credentials In Files",
		What:    "A command such as cat, tar or curl was given a file that holds secrets: /etc/shadow, SSH keys, cloud or Kubernetes credentials, a service account token, a password file. The same command had not read that file here before. The agent never sends which file or its content.",
		Why:     "Stolen passwords and keys are how an intruder moves from one machine to the next.",
		Check:   []string{"Which program started the command (the parent)? A web server or a shell nobody owns makes it urgent.", "Find out who was logged in to the machine at that time.", "Look for logins from this machine to others right after."},
		Contain: []string{"Rotate the credentials this workload or host holds, starting with the ones that open other systems.", "Restrict who can read those files."},
		Benign:  "A script that reads a service account token or a backup of the machine's settings. Close as benign with a suppression."},
	{ID: "TD-012", Title: "Network scan of private addresses", Severity: "high", Tactic: "Discovery", TechniqueID: "T1046", Technique: "Network Service Discovery",
		What:    "One program failed to connect to 20 or more different private addresses or ports within 5 minutes, and had not done so before.",
		Why:     "An application knows where its databases are. Trying many addresses is how an intruder finds the next system.",
		Check:   []string{"Which program was it (the binary)? Is it part of the application?", "Read the other signals of the same workload or host just before.", "Look in the firewall log for connections of this machine that did succeed."},
		Contain: []string{"Restrict where the workload may connect to with a network policy or a firewall rule.", "Isolate it if the program is not the application's own."},
		Benign:  "A monitoring or discovery tool, or a service whose many peers were down at once. Close as benign with a suppression."},
	{ID: "TD-013", Title: "New script in a web folder", Severity: "high", Tactic: "Persistence", TechniqueID: "T1505.003", Technique: "Server Software Component: Web Shell",
		What:    "A PHP, JSP or ASP file appeared in a folder a web server serves, written by the user the web server itself runs as. Linux only. Changes to files that were already there are not seen, nor are folders for caches and compiled templates, and more than 20 new scripts within a minute count as an update.",
		Why:     "Releases are normally copied by another user. A script the web server wrote itself is what an upload form or a hole in the application leaves behind: a web shell, open to whoever knows its address.",
		Check:   []string{"Open the file on the machine, without requesting it through the web server. Does it pass request parameters on to a command or eval?", "Search the web server's access log for the file's name: who requested it, and what did the same address request just before?", "Read the other signals of the same workload or host: commands run by the web server, files read, new connections."},
		Contain: []string{"Move the file out of the web folder and keep it, with its times, as evidence.", "Stop the web server from running scripts in its upload folders.", "Close the hole it came through and rotate every password and key the application could read."},
		Benign:  "A content management system that installs a small plugin or updates itself, or a site whose developer uploads as the web server's user."},
}

// siemRuleOf returns the rule's explanation, or a bare one for an unknown id.
func siemRuleOf(id, severity string) SiemRule {
	for _, r := range SiemRules {
		if r.ID == id {
			return r
		}
	}
	if r, ok := siemBuiltinRuleOf(id); ok {
		return r.SiemRule
	}
	return SiemRule{ID: id, Title: id, Severity: severity}
}

// SiemSample is one detection kept as evidence.
type SiemSample struct {
	Time   time.Time `json:"time"`
	Pod    string    `json:"pod"`
	Node   string    `json:"node"`
	Binary string    `json:"binary"`
	Parent string    `json:"parent"`
	// Line is the log line a detection rule matched (S1), at most siemLineN bytes.
	Line string `json:"line,omitempty"`
}

// SiemEntities are what the detections involved, counted, at most
// siemMaxEntities of each kind (the most frequent).
type SiemEntities struct {
	Pods     []NameCount `json:"pods"`
	Nodes    []NameCount `json:"nodes"`
	Binaries []NameCount `json:"binaries"`
	Parents  []NameCount `json:"parents"`
	// What detection rules' lines name (S1): users, addresses, request paths.
	Users []NameCount `json:"users"`
	IPs   []NameCount `json:"ips"`
	Paths []NameCount `json:"paths"`
}

// SiemSignal is one rule on one workload, from first to last detection.
type SiemSignal struct {
	ID                int64        `json:"id"`
	Cluster           string       `json:"cluster"`
	Namespace         string       `json:"namespace"`
	Workload          string       `json:"workload"`
	Rule              string       `json:"rule"`
	Title             string       `json:"title"`
	Severity          string       `json:"severity"`
	Tactic            string       `json:"tactic"`
	TechniqueID       string       `json:"technique_id"`
	Technique         string       `json:"technique"`
	Status            string       `json:"status"`
	Resolution        string       `json:"resolution"`
	Assignee          string       `json:"assignee"`
	SuppressedUntil   *time.Time   `json:"suppressed_until"`
	FirstSeen         time.Time    `json:"first_seen"`
	LastSeen          time.Time    `json:"last_seen"`
	Matches           int64        `json:"matches"`
	SuppressedMatches int64        `json:"suppressed_matches"`
	Entities          SiemEntities `json:"entities"`
	Samples           []SiemSample `json:"samples,omitempty"`
	UpdatedAt         time.Time    `json:"updated_at"`
}

// SiemEvent is one entry of a signal's timeline.
type SiemEvent struct {
	At     time.Time `json:"at"`
	Actor  string    `json:"actor"`
	Kind   string    `json:"kind"` // created, status, assign, note, suppress
	Detail string    `json:"detail"`
}

// SiemSignals is the Signals view of one workspace.
type SiemSignals struct {
	Workspace     Workspace     `json:"workspace"`
	Range         string        `json:"range"`
	GeneratedAt   time.Time     `json:"generated_at"`
	IngestedUntil *time.Time    `json:"ingested_until"`
	Signals       []SiemSignal  `json:"signals"`
	Trend         []NamedSeries `json:"trend"`
	// What Trend leaves out (SiemTrend).
	TrendMissing        []string   `json:"trend_missing"`
	TrendRulesUncounted bool       `json:"trend_rules_uncounted"`
	TrendRulesFrom      *time.Time `json:"trend_rules_from,omitempty"`
	Rules               []SiemRule `json:"rules"`
}

// SiemSignalDetail is one signal with its rule, timeline and neighbours.
type SiemSignalDetail struct {
	Signal  SiemSignal   `json:"signal"`
	Rule    SiemRule     `json:"rule"`
	Events  []SiemEvent  `json:"events"`
	Related []SiemSignal `json:"related"`
}

// Signal statuses and the resolutions a closed signal carries.
var (
	SiemStatuses    = []string{"open", "review", "closed"}
	SiemResolutions = []string{"true_positive", "false_positive", "benign"}
)

// ErrInvalidSiemChange is an unknown status, a closing without a resolution,
// a suppression without a reason or longer than a year, or an empty note.
var ErrInvalidSiemChange = errors.New("artemis: invalid signal change")

// ErrUnknownSignal is a signal that does not exist or lies outside the workspace.
var ErrUnknownSignal = errors.New("artemis: unknown signal")

// SiemChange is one triage action on a signal.
type SiemChange struct {
	ID             int64  `json:"id"`
	Action         string `json:"action"` // status, assign, note
	Status         string `json:"status"`
	Resolution     string `json:"resolution"`
	Assignee       string `json:"assignee"`
	Note           string `json:"note"`
	SuppressDays   int    `json:"suppress_days"`
	SuppressReason string `json:"suppress_reason"`
}

const (
	siemMaxEntities   = 20
	siemMaxSamples    = 20
	siemMaxNote       = 2000
	siemMaxSuppress   = 365
	siemFirstLookback = 24 * time.Hour
	siemMaxWindow     = 6 * time.Hour
	siemLineLimit     = 5000
	siemListLimit     = 500
	siemSource        = "artemis-threat"
	// siemRuleSource and a rule's ID are what the rule runner reads as.
	siemRuleSource = "rule:"
)

func oneOf(value string, set []string) bool {
	for _, item := range set {
		if value == item {
			return true
		}
	}
	return false
}

// Validate checks a change before it reaches the store.
func (c *SiemChange) Validate() error {
	c.Note = strings.TrimSpace(c.Note)
	c.SuppressReason = strings.TrimSpace(c.SuppressReason)
	if c.ID <= 0 {
		return ErrInvalidSiemChange
	}
	switch c.Action {
	case "status":
		if !oneOf(c.Status, SiemStatuses) {
			return ErrInvalidSiemChange
		}
		if c.Status == "closed" && !oneOf(c.Resolution, SiemResolutions) {
			return fmt.Errorf("%w: a closed signal needs a resolution", ErrInvalidSiemChange)
		}
		if c.Status != "closed" {
			c.Resolution, c.SuppressDays, c.SuppressReason = "", 0, ""
		}
		if c.SuppressDays != 0 {
			if c.Resolution == "true_positive" {
				return fmt.Errorf("%w: a true positive is not suppressed", ErrInvalidSiemChange)
			}
			if c.SuppressDays < 1 || c.SuppressDays > siemMaxSuppress {
				return fmt.Errorf("%w: suppress for 1 to 365 days", ErrInvalidSiemChange)
			}
			if c.SuppressReason == "" {
				return fmt.Errorf("%w: a suppression needs a reason", ErrInvalidSiemChange)
			}
		}
		if len(c.Note) > siemMaxNote || len(c.SuppressReason) > siemMaxNote {
			return fmt.Errorf("%w: text too long", ErrInvalidSiemChange)
		}
	case "assign":
		c.Assignee = strings.TrimSpace(c.Assignee)
		if len(c.Assignee) > 255 {
			return ErrInvalidSiemChange
		}
	case "note":
		if c.Note == "" || len(c.Note) > siemMaxNote {
			return fmt.Errorf("%w: a note needs 1 to 2000 characters", ErrInvalidSiemChange)
		}
	default:
		return ErrInvalidSiemChange
	}
	return nil
}

// --- Reading the agents' detections ---

// siemHit is one detection line.
type siemHit struct {
	At                             time.Time
	Cluster, Node                  string
	Namespace, Workload, Pod       string
	Rule, Severity, Binary, Parent string
	// Detection rules (S1): the project of a project-labelled source, how
	// many matches the hit stands for (0 is one), the matched line and what it
	// names. A sampleOnly hit adds its sample and entities, not a match.
	Project           string
	Count             float64
	Line              string
	IPs, Users, Paths []string
	sampleOnly        bool
}

var siemRuleID = regexp.MustCompile(`^[A-Z]{1,8}-[0-9]{1,4}$`)

var siemSeverities = map[string]int{"critical": 0, "high": 1, "medium": 2, "low": 3}

// threatFields are the agent's line, in its order:
// event=threat rule= severity= binary= parent= namespace= workload= pod=.
// Values end where the next key starts, so a path with a space survives.
var threatFields = []string{"rule", "severity", "binary", "parent", "namespace", "workload", "pod"}

func parseThreatLine(labels map[string]string, entry LogEntry) (siemHit, bool) {
	line := entry.Line
	if !strings.HasPrefix(line, "event=threat ") {
		return siemHit{}, false
	}
	values := map[string]string{}
	rest := line[len("event=threat"):]
	for i, key := range threatFields {
		marker := " " + key + "="
		at := strings.Index(rest, marker)
		if at < 0 {
			return siemHit{}, false
		}
		rest = rest[at+len(marker):]
		end := len(rest)
		if i+1 < len(threatFields) {
			if next := strings.Index(rest, " "+threatFields[i+1]+"="); next >= 0 {
				end = next
			}
		}
		values[key] = rest[:end]
	}
	hit := siemHit{
		At: entry.Time, Cluster: labels["cluster"], Node: labels["node"],
		Namespace: values["namespace"], Workload: values["workload"], Pod: values["pod"],
		Rule: values["rule"], Severity: values["severity"], Binary: clip(values["binary"], 512), Parent: clip(values["parent"], 512),
	}
	if hit.Parent == "-" {
		hit.Parent = ""
	}
	// The agent names the new script where other rules name the program, and
	// the web server as its parent.
	if hit.Rule == "TD-013" {
		hit.Paths = []string{hit.Binary}
		hit.Line = clip("file="+hit.Binary+" server="+hit.Parent, siemLineN)
		hit.Binary, hit.Parent = "", ""
	}
	// A host's own detection names no namespace; its workload is the host.
	host := hit.Namespace == "" && hit.Workload != "" && hit.Workload == hit.Node
	if host {
		hit.Project = labels["project"]
	}
	if !ValidLabel(hit.Cluster) || !(host || ValidLabel(hit.Namespace)) || !ValidLabel(hit.Workload) || !siemRuleID.MatchString(hit.Rule) {
		return siemHit{}, false
	}
	if _, ok := siemSeverities[hit.Severity]; !ok {
		return siemHit{}, false
	}
	if hit.Pod != "" && !ValidLabel(hit.Pod) {
		hit.Pod = ""
	}
	if hit.Node != "" && !ValidLabel(hit.Node) {
		hit.Node = ""
	}
	return hit, true
}

// siemKey groups detections into a signal.
type siemKey struct{ Cluster, Namespace, Workload, Rule string }

// siemBatch is what one pass read for one signal.
type siemBatch struct {
	Key      siemKey
	Severity string
	First    time.Time
	Last     time.Time
	Count    int64
	Entities SiemEntities
	Samples  []SiemSample
}

// groupHits turns a pass's detections into one batch per signal, the most
// severe severity, entities counted and the newest samples kept.
func groupHits(hits []siemHit) []siemBatch {
	type acc struct {
		batch                                             siemBatch
		pods, nodes, binaries, parents, users, ips, paths map[string]float64
	}
	groups := map[siemKey]*acc{}
	order := []siemKey{}
	for _, h := range hits {
		k := siemKey{h.Cluster, h.Namespace, h.Workload, h.Rule}
		g, ok := groups[k]
		if !ok {
			g = &acc{batch: siemBatch{Key: k, Severity: h.Severity, First: h.At, Last: h.At},
				pods: map[string]float64{}, nodes: map[string]float64{}, binaries: map[string]float64{}, parents: map[string]float64{},
				users: map[string]float64{}, ips: map[string]float64{}, paths: map[string]float64{}}
			groups[k] = g
			order = append(order, k)
		}
		b := &g.batch
		switch {
		case h.sampleOnly:
		case h.Count > 0:
			b.Count += int64(h.Count)
		default:
			b.Count++
		}
		if h.At.Before(b.First) {
			b.First = h.At
		}
		if h.At.After(b.Last) {
			b.Last = h.At
		}
		if siemSeverities[h.Severity] < siemSeverities[b.Severity] {
			b.Severity = h.Severity
		}
		tally(g.pods, h.Pod)
		tally(g.nodes, h.Node)
		tally(g.binaries, h.Binary)
		tally(g.parents, h.Parent)
		for _, v := range h.Users {
			tally(g.users, v)
		}
		for _, v := range h.IPs {
			tally(g.ips, v)
		}
		for _, v := range h.Paths {
			tally(g.paths, v)
		}
		b.Samples = append(b.Samples, SiemSample{Time: h.At, Pod: h.Pod, Node: h.Node, Binary: h.Binary, Parent: h.Parent, Line: h.Line})
	}
	out := make([]siemBatch, 0, len(order))
	for _, k := range order {
		g := groups[k]
		b := g.batch
		b.Entities = SiemEntities{Pods: topCounts(g.pods), Nodes: topCounts(g.nodes), Binaries: topCounts(g.binaries), Parents: topCounts(g.parents),
			Users: topCounts(g.users), IPs: topCounts(g.ips), Paths: topCounts(g.paths)}
		b.Samples = newestSamples(b.Samples, nil)
		out = append(out, b)
	}
	return out
}

func tally(m map[string]float64, name string) {
	if name != "" {
		m[name]++
	}
}

func topCounts(m map[string]float64) []NameCount {
	out := make([]NameCount, 0, len(m))
	for name, n := range m {
		out = append(out, NameCount{Name: name, Count: n})
	}
	sort.Slice(out, func(i, j int) bool {
		if out[i].Count != out[j].Count {
			return out[i].Count > out[j].Count
		}
		return out[i].Name < out[j].Name
	})
	if len(out) > siemMaxEntities {
		out = out[:siemMaxEntities]
	}
	return out
}

// mergeEntities adds a pass's entities to a signal's stored ones.
func mergeEntities(old, add SiemEntities) SiemEntities {
	merge := func(a, b []NameCount) []NameCount {
		m := map[string]float64{}
		for _, item := range a {
			m[item.Name] += item.Count
		}
		for _, item := range b {
			m[item.Name] += item.Count
		}
		return topCounts(m)
	}
	return SiemEntities{Pods: merge(old.Pods, add.Pods), Nodes: merge(old.Nodes, add.Nodes),
		Binaries: merge(old.Binaries, add.Binaries), Parents: merge(old.Parents, add.Parents),
		Users: merge(old.Users, add.Users), IPs: merge(old.IPs, add.IPs), Paths: merge(old.Paths, add.Paths)}
}

// newestSamples keeps the newest siemMaxSamples of both lists, newest first,
// each sample once (a correlation shows earlier steps again as context).
func newestSamples(a, b []SiemSample) []SiemSample {
	all := []SiemSample{}
	seen := map[SiemSample]bool{}
	for _, s := range append(append([]SiemSample{}, a...), b...) {
		if !seen[s] {
			seen[s] = true
			all = append(all, s)
		}
	}
	sort.SliceStable(all, func(i, j int) bool { return all[i].Time.After(all[j].Time) })
	if len(all) > siemMaxSamples {
		all = all[:siemMaxSamples]
	}
	return all
}

// siemAction decides what a batch does to the group's latest signal.
func siemAction(found bool, status string, suppressedUntil *time.Time, now time.Time) string {
	switch {
	case !found:
		return "create"
	case status != "closed":
		return "update"
	case suppressedUntil != nil && suppressedUntil.After(now):
		return "suppress"
	default:
		return "create"
	}
}

// --- The runner ---

// SiemStore is what SiemRunner needs from Postgres.
type SiemStore interface {
	SiemCursor(ctx context.Context, source string) (*time.Time, error)
	IngestSiem(ctx context.Context, source string, until time.Time, batches []siemBatch, now time.Time) (int, error)
}

// SiemRunner reads new detections once a minute.
type SiemRunner struct {
	store    SiemStore
	logs     LogsTraces
	interval time.Duration
	now      func() time.Time
	log      func(ctx context.Context, message string, err error)
}

// NewSiemRunner returns nil when the service cannot read logs.
func NewSiemRunner(store SiemStore, metrics *Service, log func(ctx context.Context, message string, err error)) *SiemRunner {
	if metrics == nil || metrics.lt == nil {
		return nil
	}
	return &SiemRunner{store: store, logs: metrics.lt, interval: time.Minute, now: time.Now, log: log}
}

// Run passes until ctx ends.
func (r *SiemRunner) Run(ctx context.Context) {
	if r == nil {
		return
	}
	ticker := time.NewTicker(r.interval)
	defer ticker.Stop()
	for {
		if err := r.Pass(ctx); err != nil && ctx.Err() == nil {
			r.log(ctx, "observability siem: detections could not be read", err)
		}
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
		}
	}
}

// Pass reads detections after the cursor, up to 30 s ago and at most six
// hours at a time, and stores them with the cursor in one transaction. A
// window that fills the line limit is halved until it does not, so no line
// is skipped.
func (r *SiemRunner) Pass(ctx context.Context) error {
	now := r.now().UTC()
	end := now.Add(-lokiIngestDelay)
	from, err := r.store.SiemCursor(ctx, siemSource)
	if err != nil {
		return err
	}
	start := end.Add(-siemFirstLookback)
	if from != nil {
		start = *from
	}
	if !end.After(start) {
		return nil
	}
	if end.Sub(start) > siemMaxWindow {
		end = start.Add(siemMaxWindow)
	}
	query := fmt.Sprintf(`{source=%s}`, quote(siemSource))
	var streams []LogStream
	for attempt := 0; ; attempt++ {
		pass, cancel := context.WithTimeout(ctx, 20*time.Second)
		streams, err = r.logs.LokiStreams(pass, query, start.Add(time.Nanosecond), end, siemLineLimit)
		cancel()
		if err != nil {
			return err
		}
		lines := 0
		for _, s := range streams {
			lines += len(s.Lines)
		}
		if lines < siemLineLimit || attempt >= 10 || end.Sub(start) <= time.Second {
			break
		}
		end = start.Add(end.Sub(start) / 2)
	}
	hits := []siemHit{}
	for _, s := range streams {
		for _, line := range s.Lines {
			if line.Time.After(end) {
				continue
			}
			if hit, ok := parseThreatLine(s.Labels, line); ok {
				hits = append(hits, hit)
			}
		}
	}
	_, err = r.store.IngestSiem(ctx, siemSource, end, groupHits(hits), now)
	return err
}

// --- What the page reads from Prometheus and Loki ---

// workspaceNamespaces are the namespaces whose pods the agent tagged with the
// workspace's project in the last week, so a signal outlives its pods.
// namespacesRange gives a workspace's namespaces (seen over 7 days) a
// freshness: 10 minutes (traceFreshMax); a namespace comes or goes rarely.
var namespacesRange = Range{Key: "namespaces", Duration: 7 * 24 * time.Hour}

func (s *Service) workspaceNamespaces(ctx context.Context, w Workspace) ([]string, error) {
	key := "siem-namespaces|" + w.Key()
	// Shared and served stale while a newer answer is read, not kept warm
	// (its readers are): a 7-day query over every pod's tags, read again on
	// each Home of a SIEM reader (every 45 s while kept warm) with only the
	// 5 s cache (2026-12-11).
	value, err := s.sharedFor(withoutWarming(ctx), key, namespacesRange, sharedStaleFor, func(ctx context.Context) (any, error) {
		samples, err := s.q.Query(ctx, fmt.Sprintf("group by (namespace) (last_over_time(artemis_pod_tags{cluster=%s,project=%s}[7d]))", quote(w.Cluster), quote(w.Project)), s.now())
		if err != nil {
			return nil, err
		}
		out := []string{}
		for _, sample := range samples {
			if ns := sample.Labels["namespace"]; ValidLabel(ns) {
				out = append(out, ns)
			}
		}
		sort.Strings(out)
		return out, nil
	})
	if err != nil {
		return nil, err
	}
	return value.([]string), nil
}

// WorkspaceNamespaces is workspaceNamespaces for the handler.
func (s *Service) WorkspaceNamespaces(ctx context.Context, w Workspace) ([]string, error) {
	return s.workspaceNamespaces(ctx, w)
}
