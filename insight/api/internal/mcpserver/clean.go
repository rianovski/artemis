package mcpserver

import (
	"regexp"
	"strings"
	"unicode"
)

// What an assistant reads leaves the company: it goes to the model's
// provider, and it was partly written by whoever can make a monitored
// application log something. So before any answer is written:
//
//   - credentials that applications log by mistake are replaced;
//   - characters a person would not see (terminal escapes, bidirectional and
//     zero-width characters, Unicode tags) are removed, since instructions
//     hidden in them reach a model but not the person reading along.

const redacted = "[redacted]"

// secretField is a field or attribute whose whole value is a credential, by
// the last part of its name: http.request.header.authorization, db_password.
var secretField = regexp.MustCompile(`(?i)(^|[._\-])(password|passwd|pwd|secret|client[_\-]?secret|api[_\-]?key|apikey|access[_\-]?key|private[_\-]?key|authorization|cookie|set-cookie|x-api-key|(access|refresh|id|auth|session|bearer)[_\-]?token|credentials?)$`)

var secretText = []struct {
	pattern *regexp.Regexp
	with    string
}{
	{regexp.MustCompile(`(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(-----END [A-Z ]*PRIVATE KEY-----|$)`), redacted},
	// Three dot-separated base64url parts, the first two JSON objects: a JWT.
	{regexp.MustCompile(`\beyJ[A-Za-z0-9_\-]{8,}\.eyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]*`), redacted},
	{regexp.MustCompile(`(?i)\b(bearer|basic)\s+[A-Za-z0-9._~+/\-]{12,}=*`), "$1 " + redacted},
	{regexp.MustCompile(`\b(artemis_mcp_|gh[pousr]_|github_pat_|glpat-|xox[abeoprs]-|sk-|sk_live_|rk_live_|whsec_|npm_|AIza|ya29\.)[A-Za-z0-9_\-]{16,}`), redacted},
	{regexp.MustCompile(`\b(AKIA|ASIA)[A-Z0-9]{16}\b`), redacted},
	// The password in a connection URL: scheme://user:password@host. The last
	// @ before the path ends it, as a password may hold one.
	{regexp.MustCompile(`([a-zA-Z][a-zA-Z0-9+.\-]*://[^\s:/@]*):[^\s/]+@`), "${1}:" + redacted + "@"},
	// key=value and "key": "value" in a log line, plain or escaped JSON.
	{regexp.MustCompile(`(?i)((?:password|passwd|pwd|secret|api[_\-]?key|access[_\-]?key|private[_\-]?key|(?:access|refresh|id|auth|session)[_\-]?token|accountkey|sharedaccesskey)\\?["']?\s*[=:]\s*)(\\"(?:[^"\\]|\\[^"])*\\"|"(?:[^"\\]|\\.)*"|'[^']*'|[^\s,;&"'}\]]+)`), "${1}" + redacted},
	{regexp.MustCompile(`(?i)((?:authorization|cookie|set-cookie)\\?["']?\s*[=:]\s*)(\\"(?:[^"\\]|\\[^"])*\\"|"(?:[^"\\]|\\.)*"|[^\r\n"]+)`), "${1}" + redacted},
}

var terminalEscape = regexp.MustCompile("\x1b(?:\\[[0-?]*[ -/]*[@-~]|\\][^\x07\x1b]*(?:\x07|\x1b\\\\)?|[@-_])")

// clean returns v with credentials and invisible characters taken out, and
// counts the texts it redacted.
func clean(name string, v any, count *int) any {
	switch v := v.(type) {
	case map[string]any:
		out := make(map[string]any, len(v))
		for key, child := range v {
			// Names of attributes and labels come from applications too.
			out[visible(key)] = clean(key, child, count)
		}
		return out
	case []any:
		out := make([]any, len(v))
		for i, child := range v {
			out[i] = clean(name, child, count)
		}
		return out
	case string:
		if v == "" {
			return v
		}
		if secretField.MatchString(name) {
			*count++
			return redacted
		}
		text := visible(v)
		safe := text
		for _, rule := range secretText {
			safe = rule.pattern.ReplaceAllString(safe, rule.with)
		}
		if safe != text {
			*count++
		}
		return safe
	}
	return v
}

func visible(text string) string {
	if strings.IndexFunc(text, hidden) < 0 {
		return text
	}
	return strings.Map(func(r rune) rune {
		if hidden(r) {
			return -1
		}
		return r
	}, terminalEscape.ReplaceAllString(text, ""))
}

func hidden(r rune) bool {
	switch {
	case r == '\n' || r == '\t':
		return false
	case unicode.Is(unicode.Cc, r), unicode.Is(unicode.Cf, r):
		return true // control, zero-width, bidirectional, tags
	case r >= 0xFE00 && r <= 0xFE0F, r >= 0xE0100 && r <= 0xE01EF:
		return true // variation selectors, which can carry bytes
	case r == 0x115F, r == 0x1160, r == 0x3164, r == 0xFFA0:
		return true // blank letters
	}
	return false
}
