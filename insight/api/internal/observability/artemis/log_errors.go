package artemis

import (
	"regexp"
	"sort"
	"strings"
	"time"
)

// Most services send no exception on their spans (eBPF sees the status code,
// not the error), but their logs often hold it. This reads levels and stack
// traces out of the text of log lines.

var (
	ansiCodes     = regexp.MustCompile(`\x1b\[[0-9;]*[A-Za-z]`)
	exceptionLine = regexp.MustCompile(`^\s*(?:Unhandled exception\.\s*)?([A-Za-z_][\w.$]*(?:Exception|Error))\b(?::|\s*$)`)
	stackLine     = regexp.MustCompile(`^(\s+\S|Caused by\b|---|Traceback\b|goroutine \d+)`)
	textLevels    = []struct {
		level   string
		pattern *regexp.Regexp
	}{
		{"error", regexp.MustCompile(`\b(ERROR|ERR|FATAL|CRITICAL|PANIC|Traceback)\b|^panic:|[A-Za-z_][\w.$]*(Exception|Error):`)},
		{"warn", regexp.MustCompile(`\b(WARN|WARNING|WRN)\b`)},
		{"info", regexp.MustCompile(`\b(INFO|INF)\b`)},
		{"debug", regexp.MustCompile(`\b(DEBUG|DBG|TRACE)\b`)},
	}
)

// textErrorPattern is textLevels' error rule as a Loki regexp stage.
const textErrorPattern = "| regexp `(?P<text_level>\\b(ERROR|ERR|FATAL|CRITICAL|PANIC|Traceback)\\b|[A-Za-z_][A-Za-z0-9_.$]*(Exception|Error):)`"

// levelFilter is the pipeline keeping lines at a level regex. For errors it
// also keeps lines the level detector could not read but whose text says so.
func levelFilter(levels string) string {
	if !strings.Contains(levels, "error") {
		return ` | detected_level=~"(?i)` + levels + `.*"`
	}
	return " " + textErrorPattern + ` | detected_level=~"(?i)` + levels + `.*" or (detected_level="unknown" and text_level!="")`
}

// A service that logs every finished request at info (chat app's
// Gateway: "Gateway request completed" status=404) still says how it went in
// its status field. Like a status remapper, a 5xx raises the line to error and
// a 4xx to warn; a level the service wrote above that is kept.
var (
	statusInLine = regexp.MustCompile(`(?:"(?:status|status_code|http\.status_code|http\.response\.status_code)"\s*:\s*"?|\b(?:status|status_code)=)([1-5])\d\d\b`)
	// lowLevels are the levels a status may raise.
	lowLevels = map[string]bool{"": true, "unknown": true, "trace": true, "debug": true, "info": true, "notice": true}
)

// statusLevelStage is the same rule as a Loki pipeline, so the level filter
// and the volume bars agree with the rows. regexp keeps the first match, the
// line's own status before any nested upstream one.
const statusLevelStage = " | regexp `(?:\"(?:status|status_code|http\\.status_code|http\\.response\\.status_code)\"\\s*:\\s*\"?|\\b(?:status|status_code)=)(?P<status_class>[1-5])\\d\\d\\b`" +
	" | label_format detected_level=`{{ if and (eq .status_class \"5\") (eq .detected_level \"\" \"unknown\" \"trace\" \"debug\" \"info\" \"notice\" \"warn\" \"warning\") }}error{{ else if and (eq .status_class \"4\") (eq .detected_level \"\" \"unknown\" \"trace\" \"debug\" \"info\" \"notice\") }}warn{{ else }}{{ .detected_level }}{{ end }}`"

// levelWithStatus raises a low level by the line's HTTP status.
func levelWithStatus(level, line string) string {
	m := statusInLine.FindStringSubmatch(line)
	if m == nil {
		return level
	}
	switch {
	case m[1] == "5" && (lowLevels[level] || level == "warn" || level == "warning"):
		return "error"
	case m[1] == "4" && lowLevels[level]:
		return "warn"
	}
	return level
}

// levelFromText reads a level out of a line no detector could.
func levelFromText(message string) string {
	for _, rule := range textLevels {
		if rule.pattern.MatchString(message) {
			return rule.level
		}
	}
	return ""
}

// LogException is an error found in a pod's logs.
type LogException struct {
	Type  string
	Stack string
}

const maxStackLines = 40

// findLogException looks through lines of one pod for an error between from
// and to. A stack trace wins over a line that only says error.
func findLogException(lines []LogLine, from, to time.Time) *LogException {
	sorted := append([]LogLine(nil), lines...)
	sort.SliceStable(sorted, func(i, j int) bool { return sorted[i].Time.Before(sorted[j].Time) })
	var plain *LogException
	for i, line := range sorted {
		if line.Time.Before(from) || line.Time.After(to) {
			continue
		}
		if match := exceptionLine.FindStringSubmatch(line.Message); match != nil {
			block := []string{line.Message}
			for _, next := range sorted[i+1:] {
				if len(block) == maxStackLines || !stackLine.MatchString(next.Message) {
					break
				}
				block = append(block, next.Message)
			}
			return &LogException{Type: match[1], Stack: strings.Join(block, "\n")}
		}
		if plain == nil && strings.HasPrefix(line.Level, "err") {
			plain = &LogException{Stack: line.Message}
		}
	}
	return plain
}
