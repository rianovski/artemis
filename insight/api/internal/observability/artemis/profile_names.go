package artemis

import (
	"regexp"
	"strconv"
	"strings"
)

// Frame names as the profiler reports them are symbol-table names. These make
// them readable and fold compiler clones of one function into one name.

var (
	cloneSuffix   = regexp.MustCompile(`(\.(isra|constprop|part|cold|lto_priv|llvm)(\.[0-9a-f]+)?)+$`)
	versionSuffix = regexp.MustCompile(`@@?[A-Za-z_]+[0-9.]*$`)
)

// frameName is a frame's display name.
func frameName(name string) string {
	name = versionSuffix.ReplaceAllString(cloneSuffix.ReplaceAllString(name, ""), "")
	if strings.HasPrefix(name, "_Z") {
		if plain, ok := demangle(name[2:]); ok {
			return plain
		}
	}
	return name
}

// demangle reads the name out of an Itanium C++ symbol, without the parameter
// and template lists (a flame graph box has no room for them). A symbol it
// cannot read stays as it is.
func demangle(s string) (string, bool) {
	if s == "" {
		return "", false
	}
	if s[0] != 'N' {
		s = strings.TrimPrefix(s, "L")
		part, _, ok := sourceName(s)
		return part, ok
	}
	s = strings.TrimLeft(s[1:], "KVr")
	var parts []string
	if strings.HasPrefix(s, "St") {
		parts, s = append(parts, "std"), s[2:]
	}
	for s != "" {
		switch {
		case s[0] == 'E':
			return strings.Join(parts, "::"), len(parts) > 0
		case s[0] == 'I':
			rest, ok := skipTemplateArgs(s)
			if !ok {
				return "", false
			}
			s = rest
		case s[0] == 'L':
			s = s[1:]
		case len(s) > 1 && s[0] == 'C' && s[1] >= '1' && s[1] <= '5' && len(parts) > 0:
			parts, s = append(parts, parts[len(parts)-1]), s[2:]
		case len(s) > 1 && s[0] == 'D' && s[1] >= '0' && s[1] <= '5' && len(parts) > 0:
			parts, s = append(parts, "~"+parts[len(parts)-1]), s[2:]
		default:
			part, rest, ok := sourceName(s)
			if !ok {
				return "", false
			}
			parts, s = append(parts, part), rest
		}
	}
	return "", false
}

func sourceName(s string) (name, rest string, ok bool) {
	digits := 0
	for digits < len(s) && s[digits] >= '0' && s[digits] <= '9' {
		digits++
	}
	if digits == 0 {
		return "", "", false
	}
	n, err := strconv.Atoi(s[:digits])
	if err != nil || n == 0 || digits+n > len(s) {
		return "", "", false
	}
	name = s[digits : digits+n]
	if name == "_GLOBAL__N_1" {
		name = "(anonymous)"
	}
	return name, s[digits+n:], true
}

// skipTemplateArgs returns what follows the balanced I...E at the start of s.
func skipTemplateArgs(s string) (string, bool) {
	depth := 0
	for i := 0; i < len(s); {
		c := s[i]
		switch {
		case c >= '0' && c <= '9':
			_, rest, ok := sourceName(s[i:])
			if !ok {
				// A number inside a literal or a substitution, not a name.
				i++
				continue
			}
			i = len(s) - len(rest)
			continue
		case c == 'I' || c == 'N' || c == 'J' || c == 'X' || c == 'L':
			depth++
		case c == 'E':
			depth--
			if depth == 0 {
				return s[i+1:], true
			}
		}
		i++
	}
	return "", false
}
