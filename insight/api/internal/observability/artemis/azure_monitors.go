package artemis

import (
	"context"
	"fmt"
	"strings"
)

// Monitors of an Azure application: its workspace's checked Azure resources,
// read from the Azure Monitor series the Artemis Insight collector writes each
// minute. Every value is averaged over the last 10 minutes, because Azure's
// own points arrive 2-3 minutes late and one at a time.

const azureMonitorWindow = "10m"

// azureMonitorSelector is a metric's series for one Azure application,
// narrowed to one resource when the monitor names one.
func azureMonitorSelector(w Workspace, m Monitor, name string) string {
	parts := []string{strings.TrimSuffix(strings.TrimPrefix(azureScopeOf(w), "{"), "}")}
	if m.Service != "" {
		parts = append(parts, "resourceName="+quote(m.Service))
	}
	if strings.ContainsAny(name, "|*(") {
		parts = append(parts, `__name__=~`+quote(name))
		return "{" + strings.Join(parts, ",") + "}"
	}
	return name + "{" + strings.Join(parts, ",") + "}"
}

func azureAvg(w Workspace, m Monitor, name string) string {
	return fmt.Sprintf("max by (resourceName) (avg_over_time(%s[%s]))", azureMonitorSelector(w, m, name), azureMonitorWindow)
}

// Percent metrics of several resource kinds, one template each.
const (
	azureCPUPercent     = "azure_.+_(percentage_cpu|cpu_percent|cpupercentage|node_cpu_usage_percentage|percentprocessortime)_average_percent"
	azureMemoryPercent  = "azure_.+_(memory_percent|memorypercentage|node_memory_working_set_percentage|usedmemorypercentage)_average_percent"
	azureStoragePercent = "azure_.+_(storage_percent|node_disk_usage_percentage)_average_percent"
	azureSites          = "azure_microsoft_web_sites_"
)

var azureMonitorTemplates = []MonitorTemplate{
	{Key: "azure_appservice_5xx_rate", Label: "App Service 5xx error rate", Unit: "percent", GroupedBy: "App Service", Service: true,
		DefaultWarn: floatPtr(5), DefaultCritical: 10, DefaultFor: 5, groupLabels: []string{"resourceName"},
		expr: func(w Workspace, m Monitor) string {
			return fmt.Sprintf("100 * sum by (resourceName) (avg_over_time(%s[%s])) / (sum by (resourceName) (avg_over_time(%s[%s])) > 0)",
				azureMonitorSelector(w, m, azureSites+"http5xx_total_count"), azureMonitorWindow,
				azureMonitorSelector(w, m, azureSites+"requests_total_count"), azureMonitorWindow)
		}},
	{Key: "azure_appservice_5xx", Label: "App Service 5xx responses, per minute", Unit: "count", GroupedBy: "App Service", Service: true,
		DefaultWarn: floatPtr(1), DefaultCritical: 10, DefaultFor: 5, groupLabels: []string{"resourceName"},
		expr: func(w Workspace, m Monitor) string { return azureAvg(w, m, azureSites+"http5xx_total_count") }},
	{Key: "azure_appservice_response", Label: "App Service average response time", Unit: "ms", GroupedBy: "App Service", Service: true,
		DefaultWarn: floatPtr(1000), DefaultCritical: 3000, DefaultFor: 5, groupLabels: []string{"resourceName"},
		expr: func(w Workspace, m Monitor) string {
			return "1000 * " + azureAvg(w, m, azureSites+"httpresponsetime_average_seconds")
		}},
	{Key: "azure_appservice_memory", Label: "App Service memory working set", Unit: "MB", GroupedBy: "App Service", Service: true,
		DefaultWarn: floatPtr(1024), DefaultCritical: 1536, DefaultFor: 10, groupLabels: []string{"resourceName"},
		expr: func(w Workspace, m Monitor) string {
			return azureAvg(w, m, azureSites+"memoryworkingset_average_bytes") + " / 1048576"
		}},
	{Key: "azure_cpu", Label: "Azure resource CPU (VM, plan, AKS, database, Redis)", Unit: "percent", GroupedBy: "resource", Service: true,
		DefaultWarn: floatPtr(80), DefaultCritical: 90, DefaultFor: 10, groupLabels: []string{"resourceName"},
		expr: func(w Workspace, m Monitor) string { return azureAvg(w, m, azureCPUPercent) }},
	{Key: "azure_memory", Label: "Azure resource memory (plan, AKS, database, Redis)", Unit: "percent", GroupedBy: "resource", Service: true,
		DefaultWarn: floatPtr(85), DefaultCritical: 95, DefaultFor: 10, groupLabels: []string{"resourceName"},
		expr: func(w Workspace, m Monitor) string { return azureAvg(w, m, azureMemoryPercent) }},
	{Key: "azure_storage", Label: "Azure resource storage (database, AKS node disk)", Unit: "percent", GroupedBy: "resource", Service: true,
		DefaultWarn: floatPtr(80), DefaultCritical: 90, DefaultFor: 15, groupLabels: []string{"resourceName"},
		expr: func(w Workspace, m Monitor) string { return azureAvg(w, m, azureStoragePercent) }},
}

func init() { MonitorTemplates = append(MonitorTemplates, azureMonitorTemplates...) }

// IsAzureMonitorTemplate tells the Azure templates apart.
func IsAzureMonitorTemplate(key string) bool { return strings.HasPrefix(key, "azure_") }

// MonitorTemplatesFor is what a workspace can watch: an Azure application
// only its Azure resources, any other application everything but those.
func MonitorTemplatesFor(w Workspace) []MonitorTemplate {
	out := []MonitorTemplate{}
	for _, t := range MonitorTemplates {
		if IsAzureMonitorTemplate(t.Key) == (w.Cluster == ProjectAzure) {
			out = append(out, t)
		}
	}
	return out
}

// LoadAzureScope sets what an Azure application reads from its workspace's
// checks, for the monitor runner, which has no request to learn it from.
func (a *SQLAdapter) LoadAzureScope(ctx context.Context, w Workspace) error {
	projects, err := a.Projects(ctx)
	if err != nil {
		return err
	}
	for _, p := range projects {
		if p.Workspace == w {
			items, err := a.AzureSelectionFor(ctx, p.WorkspaceID, 0)
			if err != nil {
				return err
			}
			SetAzureScope(w, items)
			return nil
		}
	}
	SetAzureScope(w, nil)
	return nil
}
