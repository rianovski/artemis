package artemis

import "fmt"

// When a disk or volume is full, from its growth of the last 6 hours. Both
// need 3 hours of history: ten minutes of an image pull say nothing about
// tomorrow.

const (
	fillWindow  = "6h"
	fillHistory = "3h"
	// fillHorizon is how far the forecast monitors look ahead, in seconds.
	fillHorizon = 86400
	// Below this share used now, growth is most likely a passing burst.
	fillFrom = 50
)

const volumeBy = "cluster, namespace, persistentvolumeclaim"

// predictedPercent is how full something will be a day from now, 100 at most,
// from its free bytes; for what is at least half full today.
func predictedPercent(free, size, sel string) string {
	return fmt.Sprintf("(clamp(100 * (1 - predict_linear(%[1]s%[3]s[%[4]s], %[6]d) / %[2]s%[3]s), 0, 100) and (100 * (1 - %[1]s%[3]s / %[2]s%[3]s) >= %[7]d) and (%[1]s%[3]s offset %[5]s))",
		free, size, sel, fillWindow, fillHistory, fillHorizon, fillFrom)
}

func hostDiskForecast(w Workspace) string {
	return fmt.Sprintf("max by (cluster, node) (%s) or max by (cluster, node) (%s)",
		predictedPercent("node_filesystem_avail_bytes", "node_filesystem_size_bytes", nodeSelector(w, hostFilesystems)),
		predictedPercent("windows_logical_disk_free_bytes", "windows_logical_disk_size_bytes", nodeSelector(w, `volume!~"HarddiskVolume.*"`)))
}

func volumeSelector(w Workspace) string { return "{cluster=" + quote(w.Cluster) + "}" }

func volumeForecast(w Workspace) string {
	sel := volumeSelector(w)
	used, capacity := fmt.Sprintf("max by (%s) (kubelet_volume_stats_used_bytes%s)", volumeBy, sel), fmt.Sprintf("max by (%s) (kubelet_volume_stats_capacity_bytes%s)", volumeBy, sel)
	return fmt.Sprintf("clamp(100 * max by (%s) (predict_linear(kubelet_volume_stats_used_bytes%s[%s], %d) and (kubelet_volume_stats_used_bytes%s offset %s)) / %s, 0, 100) and (100 * %s / %s >= %d)",
		volumeBy, sel, fillWindow, fillHorizon, sel, fillHistory, capacity, used, capacity, fillFrom)
}

// volumeFullDays is the days until a growing volume is full.
func volumeFullDays(w Workspace) string {
	sel := volumeSelector(w)
	return fmt.Sprintf("((max by (%[1]s) (kubelet_volume_stats_capacity_bytes%[2]s) - max by (%[1]s) (kubelet_volume_stats_used_bytes%[2]s)) / (max by (%[1]s) (deriv(kubelet_volume_stats_used_bytes%[2]s[%[3]s]) and (kubelet_volume_stats_used_bytes%[2]s offset %[4]s)) > 0)) / 86400",
		volumeBy, sel, fillWindow, fillHistory)
}
