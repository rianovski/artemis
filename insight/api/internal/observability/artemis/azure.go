package artemis

import (
	"context"
	"regexp"
	"sort"
	"strings"
	"time"
)

// Phase 12.8: Integrations › Azure. The hub's artemis-azure exporter reads
// Azure Monitor with a read-only service principal every five minutes and
// writes azure_* series into Prometheus. They span every subscription the
// principal sees, not a workspace, so only administrators open the page.

// AzureColumn is one metric of a resource kind. azure and agg are how Azure
// Monitor names it; metric is the series it is stored as, which keeps the
// name the hub's exporter gave it (azure_{type}_{metric}_{agg}_{unit}) so
// history reads on across the move to Artemis Insight's collector.
type AzureColumn struct {
	Key   string `json:"key"`
	Label string `json:"label"`
	Unit  string `json:"unit"`
	// Detail columns are read and charted on a resource's panel only, not
	// listed in the table.
	Detail bool `json:"detail,omitempty"`
	metric string
	factor float64
	azure  string
	agg    string
}

// AzureKind is one resource type the collector reads.
type AzureKind struct {
	Key     string        `json:"key"`
	Label   string        `json:"label"`
	Count   int           `json:"count"`
	Columns []AzureColumn `json:"columns"`
}

// AzureResource is one resource with the latest value of each column.
type AzureResource struct {
	ID            string              `json:"id"`
	Kind          string              `json:"kind"`
	Name          string              `json:"name"`
	ResourceGroup string              `json:"resource_group"`
	Subscription  string              `json:"subscription"`
	Values        map[string]*float64 `json:"values"`
	// StorageDaysLeft is when storage reaches 100% at the last seven days'
	// growth. Nil when it is not growing or the type has no storage figure.
	StorageDaysLeft *float64 `json:"storage_days_left,omitempty"`
}

// Azure is the Azure page.
type Azure struct {
	GeneratedAt   time.Time       `json:"generated_at"`
	Kinds         []AzureKind     `json:"kinds"`
	Subscriptions []string        `json:"subscriptions"`
	Resources     []AzureResource `json:"resources"`
}

// AzureDetail is one resource's charts over a range.
type AzureDetail struct {
	Range    string                   `json:"range"`
	Resource AzureResource            `json:"resource"`
	Columns  []AzureColumn            `json:"columns"`
	Series   map[string][]NamedSeries `json:"series"`
}

// Totals per one-minute grain become per-second rates (factor 1/60).
const perMinute = 1.0 / 60

// azureKind is one resource type: its Azure type and the series prefix.
type azureKind struct {
	key, label, resourceType, prefix string
	columns                          []AzureColumn
}

func col(key, label, unit, azure, agg, metric string, factor float64) AzureColumn {
	return AzureColumn{Key: key, Label: label, Unit: unit, metric: metric, factor: factor, azure: azure, agg: agg}
}

// more is a detail-only column.
func more(key, label, unit, azure, agg, metric string, factor float64) AzureColumn {
	c := col(key, label, unit, azure, agg, metric, factor)
	c.Detail = true
	return c
}

// tableColumns are the columns a resource list shows.
func tableColumns(columns []AzureColumn) []AzureColumn {
	out := make([]AzureColumn, 0, len(columns))
	for _, c := range columns {
		if !c.Detail {
			out = append(out, c)
		}
	}
	return out
}

var azureKinds = []azureKind{
	{"vm", "Virtual machines", "Microsoft.Compute/virtualMachines", "azure_microsoft_compute_virtualmachines_", []AzureColumn{
		col("cpu", "CPU", "percent", "Percentage CPU", "Average", "percentage_cpu_average_percent", 1),
		col("memory_free", "Free memory", "bytes", "Available Memory Bytes", "Average", "available_memory_bytes_average_bytes", 1),
		col("net_in", "Network in", "bytes_per_second", "Network In", "Total", "network_in_total_bytes", perMinute),
		col("net_out", "Network out", "bytes_per_second", "Network Out", "Total", "network_out_total_bytes", perMinute),
		col("disk_read", "Disk read", "bytes_per_second", "Disk Read Bytes", "Total", "disk_read_bytes_total_bytes", perMinute),
		col("disk_write", "Disk write", "bytes_per_second", "Disk Write Bytes", "Total", "disk_write_bytes_total_bytes", perMinute),
		col("available", "Available", "ratio", "VmAvailabilityMetric", "Average", "vmavailabilitymetric_average_count", 1),
	}},
	{"appservice", "App Services", "Microsoft.Web/sites", "azure_microsoft_web_sites_", []AzureColumn{
		col("requests", "Requests", "per_second", "Requests", "Total", "requests_total_count", perMinute),
		col("http5xx", "5xx", "per_second", "Http5xx", "Total", "http5xx_total_count", perMinute),
		col("http4xx", "4xx", "per_second", "Http4xx", "Total", "http4xx_total_count", perMinute),
		col("response", "Response time", "seconds", "HttpResponseTime", "Average", "httpresponsetime_average_seconds", 1),
		col("memory", "Memory", "bytes", "MemoryWorkingSet", "Average", "memoryworkingset_average_bytes", 1),
		col("cpu", "CPU time", "cores", "CpuTime", "Total", "cputime_total_seconds", perMinute),
		more("http2xx", "2xx", "per_second", "Http2xx", "Total", "http2xx_total_count", perMinute),
		more("http3xx", "3xx", "per_second", "Http3xx", "Total", "http3xx_total_count", perMinute),
		more("http401", "401", "per_second", "Http401", "Total", "http401_total_count", perMinute),
		more("http403", "403", "per_second", "Http403", "Total", "http403_total_count", perMinute),
		more("http404", "404", "per_second", "Http404", "Total", "http404_total_count", perMinute),
		more("bytes_in", "Received", "bytes_per_second", "BytesReceived", "Total", "bytesreceived_total_bytes", perMinute),
		more("bytes_out", "Sent", "bytes_per_second", "BytesSent", "Total", "bytessent_total_bytes", perMinute),
		more("queue", "Requests in queue", "count", "RequestsInApplicationQueue", "Average", "requestsinapplicationqueue_average_count", 1),
		more("instances", "Instances", "count", "InstanceCount", "Average", "instancecount_average_count", 1),
		more("connections", "Connections", "count", "AppConnections", "Average", "appconnections_average_count", 1),
		more("threads", "Threads", "count", "Threads", "Average", "threads_average_count", 1),
		more("handles", "Handles", "count", "Handles", "Average", "handles_average_count", 1),
		more("private_bytes", "Private bytes", "bytes", "PrivateBytes", "Average", "privatebytes_average_bytes", 1),
		more("io_read", "Disk read", "bytes_per_second", "IoReadBytesPerSecond", "Average", "ioreadbytespersecond_average_bytespersecond", 1),
		more("io_write", "Disk write", "bytes_per_second", "IoWriteBytesPerSecond", "Average", "iowritebytespersecond_average_bytespersecond", 1),
		more("gen2", "Gen 2 GCs", "per_second", "Gen2Collections", "Total", "gen2collections_total_count", perMinute),
	}},
	{"appplan", "App Service plans", "Microsoft.Web/serverFarms", "azure_microsoft_web_serverfarms_", []AzureColumn{
		col("cpu", "CPU", "percent", "CpuPercentage", "Average", "cpupercentage_average_percent", 1),
		col("memory", "Memory", "percent", "MemoryPercentage", "Average", "memorypercentage_average_percent", 1),
		col("http_queue", "HTTP queue", "count", "HttpQueueLength", "Average", "httpqueuelength_average_count", 1),
		more("disk_queue", "Disk queue", "count", "DiskQueueLength", "Average", "diskqueuelength_average_count", 1),
		more("bytes_in", "Received", "bytes_per_second", "BytesReceived", "Total", "bytesreceived_total_bytes", perMinute),
		more("bytes_out", "Sent", "bytes_per_second", "BytesSent", "Total", "bytessent_total_bytes", perMinute),
		more("tcp_established", "TCP established", "count", "TcpEstablished", "Average", "tcpestablished_average_count", 1),
		more("tcp_time_wait", "TCP time wait", "count", "TcpTimeWait", "Average", "tcptimewait_average_count", 1),
		more("socket_out", "Outbound sockets", "count", "SocketOutboundAll", "Average", "socketoutboundall_average_count", 1),
		more("socket_in", "Inbound sockets", "count", "SocketInboundAll", "Average", "socketinboundall_average_count", 1),
	}},
	{"aks", "Kubernetes (AKS)", "Microsoft.ContainerService/managedClusters", "azure_microsoft_containerservice_managedclusters_", []AzureColumn{
		col("cpu", "Node CPU", "percent", "node_cpu_usage_percentage", "Average", "node_cpu_usage_percentage_average_percent", 1),
		col("memory", "Node memory", "percent", "node_memory_working_set_percentage", "Average", "node_memory_working_set_percentage_average_percent", 1),
		col("disk", "Node disk", "percent", "node_disk_usage_percentage", "Average", "node_disk_usage_percentage_average_percent", 1),
	}},
	{"postgres", "PostgreSQL flexible servers", "Microsoft.DBforPostgreSQL/flexibleServers", "azure_microsoft_dbforpostgresql_flexibleservers_", []AzureColumn{
		col("cpu", "CPU", "percent", "cpu_percent", "Average", "cpu_percent_average_percent", 1),
		col("memory", "Memory", "percent", "memory_percent", "Average", "memory_percent_average_percent", 1),
		col("storage", "Storage", "percent", "storage_percent", "Average", "storage_percent_average_percent", 1),
		col("connections", "Connections", "count", "active_connections", "Average", "active_connections_average_count", 1),
	}},
	{"redis", "Redis caches", "Microsoft.Cache/redis", "azure_microsoft_cache_redis_", []AzureColumn{
		col("cpu", "CPU", "percent", "percentProcessorTime", "Average", "percentprocessortime_average_percent", 1),
		col("memory", "Memory", "percent", "usedmemorypercentage", "Average", "usedmemorypercentage_average_percent", 1),
		col("load", "Server load", "percent", "serverLoad", "Average", "serverload_average_percent", 1),
		col("clients", "Clients", "count", "connectedclients", "Average", "connectedclients_average_count", 1),
	}},
	{"mysql", "MySQL flexible servers", "Microsoft.DBforMySQL/flexibleServers", "azure_microsoft_dbformysql_flexibleservers_", []AzureColumn{
		col("cpu", "CPU", "percent", "cpu_percent", "Average", "cpu_percent_average_percent", 1),
		col("memory", "Memory", "percent", "memory_percent", "Average", "memory_percent_average_percent", 1),
		col("storage", "Storage", "percent", "storage_percent", "Average", "storage_percent_average_percent", 1),
		col("connections", "Connections", "count", "active_connections", "Average", "active_connections_average_count", 1),
	}},
	{"sql", "SQL databases", "Microsoft.Sql/servers/databases", "azure_microsoft_sql_servers_databases_", []AzureColumn{
		col("cpu", "CPU", "percent", "cpu_percent", "Average", "cpu_percent_average_percent", 1),
		col("storage", "Storage", "percent", "storage_percent", "Average", "storage_percent_average_percent", 1),
		col("workers", "Workers", "percent", "workers_percent", "Average", "workers_percent_average_percent", 1),
		col("sessions", "Sessions", "percent", "sessions_percent", "Average", "sessions_percent_average_percent", 1),
		col("failed", "Failed connections", "per_second", "connection_failed", "Total", "connection_failed_total_count", perMinute),
		col("deadlocks", "Deadlocks", "per_second", "deadlock", "Total", "deadlock_total_count", perMinute),
	}},
	{"cosmos", "Cosmos DB accounts", "Microsoft.DocumentDB/databaseAccounts", "azure_microsoft_documentdb_databaseaccounts_", []AzureColumn{
		col("ru", "Normalized RU", "percent", "NormalizedRUConsumption", "Maximum", "normalizedruconsumption_maximum_percent", 1),
		col("requests", "Requests", "per_second", "TotalRequests", "Count", "totalrequests_count_count", perMinute),
	}},
	{"appgw", "Application gateways", "Microsoft.Network/applicationGateways", "azure_microsoft_network_applicationgateways_", []AzureColumn{
		col("requests", "Requests", "per_second", "TotalRequests", "Total", "totalrequests_total_count", perMinute),
		col("failed", "Failed", "per_second", "FailedRequests", "Total", "failedrequests_total_count", perMinute),
		col("throughput", "Throughput", "bytes_per_second", "Throughput", "Total", "throughput_total_bytespersecond", perMinute),
		col("healthy", "Healthy hosts", "count", "HealthyHostCount", "Average", "healthyhostcount_average_count", 1),
		col("unhealthy", "Unhealthy hosts", "count", "UnhealthyHostCount", "Average", "unhealthyhostcount_average_count", 1),
	}},
	{"loadbalancer", "Load balancers", "Microsoft.Network/loadBalancers", "azure_microsoft_network_loadbalancers_", []AzureColumn{
		col("vip", "Frontend availability", "percent", "VipAvailability", "Average", "vipavailability_average_count", 1),
		col("dip", "Backend health", "percent", "DipAvailability", "Average", "dipavailability_average_count", 1),
	}},
	{"keyvault", "Key vaults", "Microsoft.KeyVault/vaults", "azure_microsoft_keyvault_vaults_", []AzureColumn{
		col("availability", "Availability", "percent", "Availability", "Average", "availability_average_percent", 1),
		col("latency", "API latency", "ms", "ServiceApiLatency", "Average", "serviceapilatency_average_milliseconds", 1),
		col("saturation", "Saturation", "percent", "SaturationShoebox", "Average", "saturationshoebox_average_percent", 1),
	}},
}

// azureKindOf is the kind of an Azure type ("microsoft.web/sites"), or nil.
func azureKindOf(resourceType string) *azureKind {
	for i := range azureKinds {
		if strings.EqualFold(azureKinds[i].resourceType, resourceType) {
			return &azureKinds[i]
		}
	}
	return nil
}

// azureLabels are the exporter's resource labels a page groups by.
const azureLabels = "resourceID, resourceName, resourceGroup, subscriptionName"

// azureFresh is how far back the last sample may be: the exporter writes
// every five minutes and a slow round can take a few more.
const azureFresh = "[15m]"

// A child resource (an SQL database under its server) adds one type/name pair.
var azureResourceID = regexp.MustCompile(`^/subscriptions/[0-9a-f-]{36}/resourcegroups/[a-z0-9._()-]{1,90}/providers/[a-z.]{1,60}/[a-z]{1,60}/[a-z0-9._-]{1,80}(/[a-z]{1,60}/[a-z0-9._-]{1,128})?$`)

// ValidAzureResource reports whether id is an Azure resource id as the
// exporter labels it (lower case).
func ValidAzureResource(id string) bool { return azureResourceID.MatchString(id) }

func azureColumns(columns []AzureColumn) []AzureColumn {
	return append(make([]AzureColumn, 0, len(columns)), columns...)
}

// azureStorageColumn is the percent-full column a forecast is made from.
const azureStorageColumn = "storage"

// azureGrowthWindow is how much history a storage forecast rests on.
const azureGrowthWindow = "[7d]"

// minStorageGrowth is percent per day; less is noise, not a trend.
const minStorageGrowth = 0.01

// storageDaysLeft is the days until 100% at growth percent per second.
func storageDaysLeft(current *float64, growth float64) *float64 {
	perDay := growth * 86400
	if current == nil || perDay < minStorageGrowth {
		return nil
	}
	return number(max(100-*current, 0) / perDay)
}

// Azure lists every resource the exporter reads, with each column's latest value.
func (s *Service) Azure(ctx context.Context) (*Azure, error) {
	const key = "azure"
	if value, ok := s.cached(key); ok {
		return value.(*Azure), nil
	}
	b := s.newBatch(ctx, Range{Key: "15m", Duration: 15 * time.Minute, Step: time.Minute, Window: 5 * time.Minute})
	for _, kind := range azureKinds {
		for _, column := range tableColumns(kind.columns) {
			b.instant(kind.key+"|"+column.Key, "max by ("+azureLabels+") (last_over_time("+kind.prefix+column.metric+azureFresh+"))")
		}
		for _, column := range kind.columns {
			if column.Key == azureStorageColumn {
				b.instant(kind.key+"|growth", "max by ("+azureLabels+") (deriv("+kind.prefix+column.metric+azureGrowthWindow+"))")
			}
		}
	}
	if err := b.wait(); err != nil {
		return nil, err
	}
	out := &Azure{GeneratedAt: b.at.UTC(), Kinds: []AzureKind{}, Subscriptions: []string{}, Resources: []AzureResource{}}
	subscriptions := map[string]bool{}
	for _, kind := range azureKinds {
		byID := map[string]*AzureResource{}
		order := []string{}
		for _, column := range tableColumns(kind.columns) {
			for _, sample := range b.samples[kind.key+"|"+column.Key] {
				id := sample.Labels["resourceID"]
				if id == "" {
					continue
				}
				r := byID[id]
				if r == nil {
					r = &AzureResource{ID: id, Kind: kind.key, Name: azureName(sample.Labels), ResourceGroup: sample.Labels["resourceGroup"],
						Subscription: sample.Labels["subscriptionName"], Values: map[string]*float64{}}
					byID[id] = r
					order = append(order, id)
				}
				r.Values[column.Key] = number(sample.Value * column.factor)
			}
		}
		for _, sample := range b.samples[kind.key+"|growth"] {
			if r := byID[sample.Labels["resourceID"]]; r != nil {
				r.StorageDaysLeft = storageDaysLeft(r.Values[azureStorageColumn], sample.Value)
			}
		}
		sort.SliceStable(order, func(i, j int) bool {
			return strings.ToLower(byID[order[i]].Name) < strings.ToLower(byID[order[j]].Name)
		})
		out.Kinds = append(out.Kinds, AzureKind{Key: kind.key, Label: kind.label, Count: len(order), Columns: azureColumns(tableColumns(kind.columns))})
		for _, id := range order {
			out.Resources = append(out.Resources, *byID[id])
			if name := byID[id].Subscription; name != "" {
				subscriptions[name] = true
			}
		}
	}
	for name := range subscriptions {
		out.Subscriptions = append(out.Subscriptions, name)
	}
	sort.Strings(out.Subscriptions)
	s.remember(key, out)
	return out, nil
}

// AzureResource charts one resource's columns over a range. An id that is
// not an Azure resource id is ErrInvalidQuery; one nothing reports is nil.
func (s *Service) AzureResource(ctx context.Context, r Range, id string) (*AzureDetail, error) {
	if !ValidAzureResource(id) {
		return nil, ErrInvalidQuery
	}
	kindIndex := -1
	for i, kind := range azureKinds {
		if strings.HasPrefix(kind.prefix, "azure_"+strings.ReplaceAll(azureProvider(id), ".", "_")+"_") {
			kindIndex = i
			break
		}
	}
	if kindIndex < 0 {
		return nil, ErrInvalidQuery
	}
	kind := azureKinds[kindIndex]
	key := "azure|" + r.Key + "|" + id
	if value, ok := s.cached(key); ok {
		return value.(*AzureDetail), nil
	}
	if r.Step < 5*time.Minute {
		r.Step = 5 * time.Minute
	}
	b := s.newBatch(ctx, r)
	sel := `{resourceID=` + quote(id) + `}`
	for _, column := range kind.columns {
		b.rangeQuery(column.Key, "max by ("+azureLabels+") (last_over_time("+kind.prefix+column.metric+sel+azureFresh+"))")
	}
	if err := b.wait(); err != nil {
		return nil, err
	}
	out := &AzureDetail{Range: r.Key, Columns: azureColumns(kind.columns), Series: map[string][]NamedSeries{}}
	found := false
	for _, column := range kind.columns {
		series := b.series[column.Key]
		for _, s := range series {
			if !found {
				out.Resource = AzureResource{ID: id, Kind: kind.key, Name: azureName(s.Labels), ResourceGroup: s.Labels["resourceGroup"],
					Subscription: s.Labels["subscriptionName"], Values: map[string]*float64{}}
				found = true
			}
			if n := len(s.Points); n > 0 {
				out.Resource.Values[column.Key] = number(s.Points[n-1].V * column.factor)
			}
		}
		lines := named(series, "resourceName", column.factor)
		for i := range lines {
			lines[i].Name = column.Label
		}
		out.Series[column.Key] = lines
	}
	if !found {
		return nil, nil
	}
	s.remember(key, out)
	return out, nil
}

// azureProvider is "microsoft.compute_virtualmachines" style: the provider
// namespace and type of a resource id, joined as the exporter names metrics.
// A child resource adds its own type ("microsoft.sql_servers_databases").
func azureProvider(id string) string {
	parts := strings.Split(id, "/")
	// "", subscriptions, <id>, resourcegroups, <rg>, providers, <ns>, <type>, <name>[, <child type>, <child name>]
	switch len(parts) {
	case 9:
		return parts[6] + "_" + parts[7]
	case 11:
		return parts[6] + "_" + parts[7] + "_" + parts[9]
	}
	return ""
}

// azureName is the resource's name. The exporter labels a child resource
// with its parent's name, so an SQL database reads "server/database".
func azureName(labels map[string]string) string {
	name := labels["resourceName"]
	parts := strings.Split(labels["resourceID"], "/")
	if len(parts) == 11 {
		return name + "/" + parts[10]
	}
	return name
}
