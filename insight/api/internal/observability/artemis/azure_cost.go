package artemis

import (
	"context"
	"sort"
	"sync"
	"time"
)

// Azure bills per subscription and service, not per resource here, so cost is
// shown per resource type and subscription. other holds the billing data.

// azureServiceKinds maps Azure's billing service to the page's resource type.
var azureServiceKinds = map[string]string{
	"Virtual Machines":              "vm",
	"Azure Kubernetes Service":      "aks",
	"Azure Database for PostgreSQL": "postgres",
	"Redis Cache":                   "redis",
	"Azure Database for MySQL":      "mysql",
	"SQL Database":                  "sql",
	"Azure Cosmos DB":               "cosmos",
	"Application Gateway":           "appgw",
	"Load Balancer":                 "loadbalancer",
	"Key Vault":                     "keyvault",
}

// AzureServiceCost is one service in one subscription over two 30-day periods.
type AzureServiceCost struct {
	Service      string
	Subscription string
	Recent       float64
	Previous     float64
}

// AzureSubscriptionCost is one subscription's cost of a resource type.
type AzureSubscriptionCost struct {
	Name string  `json:"name"`
	Cost float64 `json:"cost"`
}

// AzureKindCost is what a resource type cost in the last 30 days and the 30 before.
type AzureKindCost struct {
	Kind          string                  `json:"kind"`
	Recent        float64                 `json:"recent"`
	Previous      float64                 `json:"previous"`
	Subscriptions []AzureSubscriptionCost `json:"subscriptions"`
}

// AzureCost is the cost of the Azure page's resource types, in USD.
type AzureCost struct {
	Through string          `json:"through"`
	Kinds   []AzureKindCost `json:"kinds"`
}

// BuildAzureCost sums billing rows per resource type; other services are left out.
func BuildAzureCost(rows []AzureServiceCost, through string) *AzureCost {
	byKind := map[string]*AzureKindCost{}
	for _, row := range rows {
		kind, ok := azureServiceKinds[row.Service]
		if !ok {
			continue
		}
		entry := byKind[kind]
		if entry == nil {
			entry = &AzureKindCost{Kind: kind, Subscriptions: []AzureSubscriptionCost{}}
			byKind[kind] = entry
		}
		entry.Recent += row.Recent
		entry.Previous += row.Previous
		if row.Recent > 0 {
			entry.Subscriptions = append(entry.Subscriptions, AzureSubscriptionCost{Name: row.Subscription, Cost: row.Recent})
		}
	}
	out := &AzureCost{Through: through, Kinds: []AzureKindCost{}}
	for _, entry := range byKind {
		sort.Slice(entry.Subscriptions, func(i, j int) bool {
			a, b := entry.Subscriptions[i], entry.Subscriptions[j]
			if a.Cost != b.Cost {
				return a.Cost > b.Cost
			}
			return a.Name < b.Name
		})
		out.Kinds = append(out.Kinds, *entry)
	}
	sort.Slice(out.Kinds, func(i, j int) bool { return out.Kinds[i].Kind < out.Kinds[j].Kind })
	return out
}

// AzureCostReader reads billing rows at most once per ttl: they change only
// when other syncs, every six hours.
type AzureCostReader struct {
	read func(ctx context.Context) ([]AzureServiceCost, string, error)
	ttl  time.Duration
	now  func() time.Time

	mu     sync.Mutex
	cached *AzureCost
	at     time.Time
}

func NewAzureCostReader(read func(ctx context.Context) ([]AzureServiceCost, string, error)) *AzureCostReader {
	return &AzureCostReader{read: read, ttl: 10 * time.Minute, now: time.Now}
}

func (r *AzureCostReader) AzureCost(ctx context.Context) (*AzureCost, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.cached != nil && r.now().Sub(r.at) < r.ttl {
		return r.cached, nil
	}
	rows, through, err := r.read(ctx)
	if err != nil {
		return nil, err
	}
	r.cached, r.at = BuildAzureCost(rows, through), r.now()
	return r.cached, nil
}
