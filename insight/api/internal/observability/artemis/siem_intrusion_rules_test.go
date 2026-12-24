package artemis

import (
	"context"
	"regexp"
	"strconv"
	"strings"
	"testing"
	"time"
)

// linePatterns are the line filters of a rule's pipeline, as the log store
// reads them: every |~ must match.
func linePatterns(t *testing.T, r *SiemDetectionRule) []*regexp.Regexp {
	t.Helper()
	out := []*regexp.Regexp{}
	for _, part := range strings.Split(r.pipeline, " |~ ")[1:] {
		text, err := strconv.Unquote(part)
		if err != nil {
			t.Fatalf("%s: %s: %v", r.ID, part, err)
		}
		out = append(out, regexp.MustCompile(text))
	}
	return out
}

func TestSiemIntrusionRulesReadTheRightLines(t *testing.T) {
	combined := func(request string, status string) string {
		return `203.0.113.9 - - [24/Dec/2026:10:00:00 +0000] "` + request + ` HTTP/1.1" ` + status + ` 512 "-" "Mozilla/5.0"`
	}
	iis := func(path, query, status string) string {
		return `method=POST path=` + path + ` query="` + query + `" port=443 client_ip=203.0.113.9 user_agent="Mozilla/5.0 (Windows NT 10.0)" status=` + status + ` substatus=0 win32_status=0 duration_ms=12`
	}
	webShell := map[string]bool{
		combined("POST /uploads/2026/x.php", "200"):                       true,
		combined("GET /app/images/logo.jsp?cmd=whoami", "200"):            true,
		combined("GET /wso2.php", "200"):                                  true,
		combined("GET /report?a=1&cmd=cat%20/etc/passwd", "200"):          true,
		combined("GET /avatar/upload/a.aspx;.jpg", "200"):                 true,
		iis("/userfiles/a.ashx", "", "200"):                               true,
		iis("/default.aspx", "cmd=whoami", "200"):                         true,
		combined("POST /uploads/2026/x.php", "404"):                       false,
		combined("GET /uploads/2026/photo.png", "200"):                    false,
		combined("GET /uploads/manual.php.pdf", "200"):                    false,
		combined("POST /upload.php", "200"):                               false,
		combined("GET /orders?command=refund&id=7", "200"):                false,
		combined("GET /search?exec=netflix", "200"):                       false,
		combined("GET /list?command=lsp", "200"):                          false,
		iis("/userfiles/a.ashx", "", "500"):                               false,
		iis("/default.aspx", "id=7", "200"):                               false,
		`handler GET /uploads/x.php failed with status 200`:               false,
		`{"path":"/uploads/a.php","status":200}`:                          false,
		combined("GET /images/view/2026/12/24/banner.webp?v=.php", "200"): false,
	}
	statement := func(text string) string {
		return `level="info" queryid="77" querytext="` + text + `" datname="erp"`
	}
	cases := map[string]map[string]bool{
		"SH-007": webShell,
		"SA-004": webShell,
		"SD-002": {
			statement("EXEC master..xp_cmdshell ?"):                  true,
			statement("COPY loot FROM PROGRAM $1"):                   true,
			statement("copy (select * from pay) to  program 'curl'"): true,
			statement("SELECT * FROM pay INTO OUTFILE ?"):            true,
			statement("SELECT lo_export($1, $2)"):                    true,
			statement("COPY orders FROM STDIN"):                      false,
			statement("SELECT program FROM copy_jobs"):               false,
			statement("INSERT INTO outfile_log VALUES ($1)"):         false,
		},
		"SD-003": {
			`level="info" datname="erp" user="app" app="pg_dump" client="10.0.0.9:5555" state="active"`: true,
			`level="info" datname="erp" user="app" app="pg_dumper-ui"`:                                  true,
			`level="info" datname="erp" user="app" app="orders" state="active"`:                         false,
			`level="info" queryid="1" querytext="select 'pg_dump'"`:                                     false,
		},
	}
	service := func(path string) string {
		return `event=service_installed event_id=7045 service=x path="` + path + `" account=LocalSystem`
	}
	cases["SW-005"] = map[string]bool{
		service(`%SystemRoot%\\PSEXESVC.exe`):                                   true,
		service(`%COMSPEC% /Q /c echo cd ^> \\\\127.0.0.1\\ADMIN$\\__1`):        true,
		service(`cmd /c start C:\\x.exe`):                                       true,
		service(`\"C:\\Windows\\System32\\cmd.exe\" /c calc`):                   true,
		service(`C:\\Users\\Public\\svc.exe`):                                   true,
		service(`C:\\Windows\\Temp\\a.exe`):                                     true,
		service(`\"C:\\Program Files\\Google\\Update\\GoogleUpdate.exe\" /svc`): false,
		service(`C:\\Program Files\\Contoso\\commander.exe /start`):             false,
	}
	cases["SW-004"] = map[string]bool{
		`event=account_created event_id=4720 user=x by=y`:            true,
		`event=admin_added event_id=4732 member=S-1 group=Admins`:    true,
		`event=group_member_added event_id=4732 member=S-1 group=HR`: false,
	}
	sap := func(event, user string) string {
		return "event=" + event + " id=X sid=PRD instance=D00 client=100 user=" + user + " ip=10.0.0.9 at=2026-12-24T17:15:01"
	}
	cases["ER-001"] = map[string]bool{sap("sap_logon_failed", "ANA"): true, sap("sap_rfc_logon_failed", "ANA"): true, sap("sap_logon", "ANA"): false}
	cases["ER-003"] = map[string]bool{
		sap("sap_logon", "SAP*"): true, sap("sap_logon", "DDIC"): true, sap("sap_logon", "SAPSUPPORT"): false,
		sap("sap_logon", "ANA") + ` detail="user=DDIC"`: false, sap("sap_logon_failed", "DDIC"): false,
	}
	cases["ER-007"] = map[string]bool{sap("sap_audit_changed", "ANA"): true, sap("sap_system_opened", "ANA"): true, sap("sap_audit", "ANA"): false}
	cases["ER-008"] = map[string]bool{
		"2026-12-24 17:15:01;indexserver;hana1;HDB;00;30003;HDB;10.0.0.9;pc;1;5;p;CRITICAL;DROP AUDIT POLICY;SYSTEM;;;;;;;SUCCESSFUL;":    true,
		"2026-12-24 17:15:01;indexserver;hana1;HDB;00;30003;HDB;10.0.0.9;pc;1;5;p;CRITICAL;ALTER AUDIT POLICY;SYSTEM;;;;;;;UNSUCCESSFUL;": false,
		"2026-12-24 17:15:01;indexserver;hana1;HDB;00;30003;HDB;10.0.0.9;pc;1;5;p;INFO;CONNECT;SYSTEM;;;;;;;SUCCESSFUL;":                  false,
	}
	for id, lines := range cases {
		r := builtin(t, id)
		for line, want := range lines {
			got := true
			for _, re := range linePatterns(t, r) {
				got = got && re.MatchString(line)
			}
			if got != want {
				t.Errorf("%s on %s: %v, want %v", id, line, got, want)
			}
		}
	}
	if m := builtin(t, "SD-003").valuePattern.FindStringSubmatch(`app="pg_dumpall"`); m == nil || m[1] != "pg_dumpall" {
		t.Fatalf("dump tool read as %v", m)
	}
}

// A web application that starts talking to the network behind the cluster is
// reported once it has been watched for a week, though it never had a
// connection to compare with.
func TestSiemFirstPrivateConnectionOfAWorkload(t *testing.T) {
	flow := func(pod string) Sample {
		return Sample{Labels: map[string]string{"cluster": "dev", "src_namespace": "shop", "src_pod": "shop/" + pod}, Value: 1}
	}
	m := &ruleMetrics{answer: func(q string) []Sample {
		if strings.Contains(q, `remote_service="unresolved"`) {
			return []Sample{flow("web-6d9f7b8c5d-abcde"), flow("web-6d9f7b8c5d-fghij")}
		}
		return []Sample{flow("web-6d9f7b8c5d-abcde"), flow("api-7c8d9e6f5a-zzzzz")}
	}}
	r := builtin(t, "SN-001")
	win := siemWindow{Start: ruleNow.Add(-10 * time.Minute), End: ruleNow}
	run := func(seen ruleSeen) siemResult {
		t.Helper()
		res, err := (&siemEngine{metrics: m, seen: seen}).evaluate(context.Background(), r, siemScope{}, win)
		if err != nil {
			t.Fatal(err)
		}
		return res
	}
	week := ruleNow.Add(-8 * 24 * time.Hour)
	res := run(ruleSeen{"dev/shop/web": {Since: week, Values: map[string]bool{}}})
	if len(res.Hits) != 1 || res.Hits[0].Workload != "web" || res.Hits[0].Namespace != "shop" || len(res.Hits[0].Users) != 0 ||
		!strings.Contains(res.Hits[0].Line, "private address outside the cluster") {
		t.Fatalf("hits %+v", res.Hits)
	}
	// Both workloads are remembered as watched, the connection as seen.
	marks, values := 0, 0
	for _, s := range res.Seen {
		if s.Value == "" {
			marks++
		} else {
			values++
		}
	}
	if marks != 2 || values != 1 {
		t.Fatalf("seen %+v", res.Seen)
	}
	if res := run(ruleSeen{"dev/shop/web": {Since: week, Values: map[string]bool{"unresolved": true}}}); len(res.Hits) != 0 {
		t.Fatalf("a known destination was reported: %+v", res.Hits)
	}
	if res := run(ruleSeen{}); len(res.Hits) != 0 || len(res.Seen) != 3 {
		t.Fatalf("a new workload does not learn first: %+v", res)
	}
	if !strings.Contains(m.queries[0], `role="client"`) || !strings.Contains(m.queries[0], "[10m]") {
		t.Fatalf("query %s", m.queries[0])
	}
}

// A host nobody had logged in to for a week still reports its first login.
func TestSiemQuietHostsAreWatched(t *testing.T) {
	logs := &ruleLogs{vector: func(q string, _ time.Time) []Sample {
		if strings.Contains(q, "|") && strings.Contains(q, "session opened") {
			t.Errorf("the watched read is narrowed: %s", q)
		}
		return []Sample{{Labels: map[string]string{"cluster": "vms", "project": "vms", "node": "vm9"}, Value: 4000}}
	}}
	e := &siemEngine{logs: logs, seen: ruleSeen{}}
	first, err := e.learn(context.Background(), builtin(t, "SH-005"), siemScope{}, ruleNow)
	if err != nil {
		t.Fatal(err)
	}
	if len(first) != 1 || first[0].Scope != "vms//vm9" || first[0].Value != "" {
		t.Fatalf("learned %+v", first)
	}
	// The next rule over the same source shares the read.
	n := len(logs.queries)
	if _, err := e.learn(context.Background(), builtin(t, "SH-006"), siemScope{}, ruleNow); err != nil {
		t.Fatal(err)
	}
	if got := len(logs.queries) - n; got != 7 {
		t.Fatalf("%d reads, want the 7 days' lines alone", got)
	}
}

func TestSiemRemoteDesktopAfterFailures(t *testing.T) {
	at := func(min int, line string) LogEntry {
		return LogEntry{Time: ruleNow.Add(-time.Duration(min) * time.Minute), Line: line}
	}
	lines := []LogEntry{at(1, "event=login event_id=4624 user=sapadm domain=CORP ip=10.20.4.17 logon_type=10")}
	for i := 0; i < 5; i++ {
		lines = append(lines, at(10+i, "event=login_failed event_id=4625 user=sapadm domain=CORP ip=10.20.4.17 logon_type=3"))
	}
	streams := []LogStream{{Labels: map[string]string{"cluster": "vms", "project": "erp", "node": "win-1"}, Lines: lines}}
	e := &siemEngine{logs: &ruleLogs{streams: func(string, time.Time, time.Time) []LogStream { return streams }}}
	res, err := e.evaluate(context.Background(), builtin(t, "SW-002"), siemScope{}, siemWindow{Start: ruleNow.Add(-5 * time.Minute), End: ruleNow})
	if err != nil {
		t.Fatal(err)
	}
	found := groupHits(res.Hits)
	if len(found) != 1 || found[0].Count != 1 || found[0].Key.Workload != "win-1" || found[0].Entities.IPs[0].Name != "10.20.4.17" || found[0].Entities.Users[0].Name != "sapadm" {
		t.Fatalf("found %+v", found)
	}
}

// A SAP login is tied to the refusals before it by the address, or by the
// terminal's name where SAP writes no address.
func TestSiemSapLoginAfterFailures(t *testing.T) {
	for _, from := range []string{"ip=10.20.4.17", "terminal=PC-0417"} {
		at := func(min int, event string) LogEntry {
			return LogEntry{Time: ruleNow.Add(-time.Duration(min) * time.Minute), Line: "event=" + event + " id=X sid=PRD instance=D00 client=100 user=ANA " + from}
		}
		lines := []LogEntry{at(1, "sap_rfc_logon")}
		for i := 0; i < 5; i++ {
			lines = append(lines, at(10+i, "sap_logon_failed"))
		}
		streams := []LogStream{{Labels: map[string]string{"cluster": "vms", "project": "erp", "node": "sap-1", "source": "sap"}, Lines: lines}}
		e := &siemEngine{logs: &ruleLogs{streams: func(string, time.Time, time.Time) []LogStream { return streams }}}
		res, err := e.evaluate(context.Background(), builtin(t, "ER-002"), siemScope{}, siemWindow{Start: ruleNow.Add(-5 * time.Minute), End: ruleNow})
		if err != nil {
			t.Fatal(err)
		}
		found := groupHits(res.Hits)
		if len(found) != 1 || found[0].Key.Workload != "sap-1" || found[0].Entities.Users[0].Name != "ANA" {
			t.Fatalf("%s: found %+v", from, found)
		}
	}
}

// A workload that uploads a dump is reported; one that always sends that much,
// one that sends little and one watched for less than a week are not.
func TestSiemWorkloadSendsFarMoreThanBefore(t *testing.T) {
	const gib = float64(1 << 30)
	pod := func(name string, v float64) Sample {
		return Sample{Labels: map[string]string{"cluster": "dev", "src_namespace": "shop", "src_pod": "shop/" + name}, Value: v}
	}
	web, backup, young, small := "web-6d9f7b8c5d-abcde", "backup-7c8d9e6f5a-zzzzz", "young-5b6c7d8e9f-aaaaa", "small-5b6c7d8e9f-bbbbb"
	m := &ruleMetrics{answer: func(q string) []Sample {
		switch {
		case strings.Contains(q, "flows_query_success"):
			// The agent reports every 15 seconds: 120 reports in 30 minutes.
			return []Sample{{Labels: map[string]string{"cluster": "dev"}, Value: 120}}
		case strings.HasPrefix(q, "max_over_time"):
			// Last week web's earlier pod sent little, the backup as much as now.
			return []Sample{pod("web-5c8e6a7b4c-older", 0.1*gib), pod(backup, 7*gib)}
		case strings.Contains(q, "conn_active"):
			return []Sample{pod("web-5c8e6a7b4c-older", 1), pod(backup, 1), pod(small, 1)}
		}
		// Sums over 120 reports of amounts per 30 seconds: twice what was sent.
		return []Sample{pod(web, 8*gib), pod(backup, 8*gib), pod(young, 8*gib), pod(small, 1.5*gib)}
	}}
	res, err := (&siemEngine{metrics: m}).evaluate(context.Background(), builtin(t, "SN-003"), siemScope{}, siemWindow{Start: ruleNow.Add(-30 * time.Minute), End: ruleNow})
	if err != nil {
		t.Fatal(err)
	}
	if len(res.Hits) != 1 || res.Hits[0].Workload != "web" || res.Hits[0].Pod != web ||
		res.Hits[0].Line != "shop/web sent 4.0 GiB out of the cluster in 30 minutes; at most 51 MiB in the week before" {
		t.Fatalf("hits %+v", res.Hits)
	}
	if q := m.queries[0]; !strings.Contains(q, `role="client"`) || !strings.Contains(q, `remote_service=~"external|unresolved"`) || !strings.Contains(q, "[30m]") {
		t.Fatalf("query %s", q)
	}
}
