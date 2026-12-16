package artemis

import (
	"strings"
	"testing"
	"time"
)

func TestLevelFromText(t *testing.T) {
	for message, want := range map[string]string{
		"[Nest] 27 - 11/02/2026   ERROR [TypeOrmModule] Unable to connect":       "error",
		"Microsoft.IdentityModel.Tokens.SecurityTokenExpiredException: IDX10223": "error",
		"[09:29:09 INF] Request finished HTTP/1.1 GET - 500":                     "info",
		"[09:29:09 WRN] slow": "warn",
		"nothing to say":      "",
		"0 errors so far":     "",
	} {
		if got := levelFromText(message); got != want {
			t.Errorf("levelFromText(%q) = %q, want %q", message, got, want)
		}
	}
}

func TestColourCodesAreRemovedAndLevelsRead(t *testing.T) {
	lines := toLines([]LogStream{{Labels: map[string]string{"detected_level": "unknown"}, Lines: []LogEntry{{Time: time.Unix(1, 0), Line: "\x1b[31m  ERROR\x1b[39m boom"}}}})
	if lines[0].Message != "  ERROR boom" || lines[0].Level != "error" {
		t.Fatalf("%+v", lines[0])
	}
}

func TestErrorLevelFilterKeepsUnreadLinesThatSayError(t *testing.T) {
	got := levelFilter("error")
	if !strings.Contains(got, `| regexp `) || !strings.Contains(got, `detected_level="unknown" and text_level!=""`) {
		t.Fatal(got)
	}
	if got := levelFilter("warn"); strings.Contains(got, "regexp") {
		t.Fatal(got)
	}
}

func TestFindLogException(t *testing.T) {
	at := time.Unix(1000, 0)
	line := func(s int, level, message string) LogLine {
		return LogLine{Time: at.Add(time.Duration(s) * time.Second), Level: level, Message: message}
	}
	lines := []LogLine{
		line(0, "info", "[INF] Request starting"),
		line(1, "error", "[ERR] request failed"),
		line(2, "error", "Microsoft.Tokens.SecurityTokenExpiredException: IDX10223: expired"),
		line(2, "", "   at System.Jwt.Validate(String token)"),
		line(2, "", "   at Dealer.Auth.Run()"),
		line(3, "info", "[INF] Request finished - 500"),
		line(9, "error", "OtherError: later, outside the window"),
	}
	got := findLogException(lines, at, at.Add(5*time.Second))
	if got == nil || got.Type != "Microsoft.Tokens.SecurityTokenExpiredException" || strings.Count(got.Stack, "\n") != 2 || strings.Contains(got.Stack, "finished") {
		t.Fatalf("%+v", got)
	}
	got = findLogException(lines[:2], at, at.Add(5*time.Second))
	if got == nil || got.Type != "" || got.Stack != "[ERR] request failed" {
		t.Fatalf("plain error: %+v", got)
	}
	if got := findLogException(lines[:1], at, at.Add(5*time.Second)); got != nil {
		t.Fatalf("no error: %+v", got)
	}
}

func TestLatencyBuckets(t *testing.T) {
	got := latencyBuckets([]Sample{
		{Labels: map[string]string{"le": "+Inf"}, Value: 10},
		{Labels: map[string]string{"le": "0.1"}, Value: 7},
		{Labels: map[string]string{"le": "0.005"}, Value: 4},
	})
	if len(got) != 3 || *got[0].UpperMs != 5 || got[0].Count != 4 || got[1].Count != 3 || got[2].UpperMs != nil || got[2].Count != 3 {
		t.Fatalf("%+v", got)
	}
}

func TestLevelWithStatus(t *testing.T) {
	for _, c := range []struct{ level, line, want string }{
		{"info", `{"level":"INFO","msg":"Gateway request completed","status":404}`, "warn"},
		{"info", `{"msg":"done","status":503}`, "error"},
		{"warn", `{"msg":"done","status":502}`, "error"},
		{"error", `{"msg":"done","status":404}`, "error"},
		{"info", `{"msg":"done","status":200,"upstreams":[{"status":500}]}`, "info"},
		{"info", `level=info msg=done status=429`, "warn"},
		{"info", `{"msg":"done","http.response.status_code":"500"}`, "error"},
		{"info", `{"msg":"status page has 404 links"}`, "info"},
		{"", `GET /x 404`, ""},
	} {
		if got := levelWithStatus(c.level, c.line); got != c.want {
			t.Errorf("%s %q: got %q, want %q", c.level, c.line, got, c.want)
		}
	}
}
