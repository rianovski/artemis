package httpapi

import "strings"

// teamList splits a comma-separated team list the way a session lists them.
func teamList(teams string) []string {
	var out []string
	for _, team := range strings.Split(teams, ",") {
		if team = strings.TrimSpace(team); team != "" {
			out = append(out, team)
		}
	}
	return out
}
