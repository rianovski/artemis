package artemis

// mobileFieldKeys are the line fields a session timeline shows per kind; the
// rest of a line is either already a column or not worth a row.
var mobileFieldKeys = map[string][]string{
	"app_start":      {"start_type", "phase_process_ms", "phase_application_ms", "phase_first_frame_ms"},
	"screen":         {"ttid_ms", "ttfd_ms", "ttfd_source", "time_spent_ms", "frames_total", "frames_slow", "frames_frozen", "requests", "errors", "actions"},
	"action":         {"action_type", "action_target", "action_target_type", "frustration", "action_requests", "action_errors"},
	"request":        {"graphql_outcome", "graphql_error_code", "graphql_error_count", "network_type", "error_type", "first_party", "response_size"},
	"crash":          {"crash_kind", "thread"},
	"anr":            {"anr_source", "thread"},
	"freeze":         {"thread"},
	"exit":           {"exit_reason", "exit_description", "exit_importance"},
	"network":        {"network_type", "network_previous", "network_online", "offline_ms"},
	"vitals":         {"battery_level", "battery_charging", "thermal", "power_save", "storage_free_mb", "memory_available_mb", "memory_low", "memory_app_mb"},
	"memory_warning": {"memory_trim_level", "memory_pss_mb"},
	"journey":        {"journey", "journey_step", "outcome"},
	"session":        {"replay", "network_type", "user_role"},
	"custom":         {"event", "outcome", "error_type"},
}

// mobileFields picks a kind's fields from its line (and any custom_ field).
func mobileFields(kind, line string) map[string]string {
	out := map[string]string{}
	for _, key := range mobileFieldKeys[kind] {
		if v := logfmtValue(line, key); v != "" {
			out[key] = v
		}
	}
	if kind == "custom" {
		for key, v := range customFields(line) {
			out["custom_"+key] = v
		}
	}
	if len(out) == 0 {
		return nil
	}
	return out
}
