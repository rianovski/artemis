package artemis

import (
	"context"
	"fmt"
	"regexp"
	"strings"
)

// Service kinds (phase 15.0). The list opens on applications; platform
// components and CronJob runs are one filter away instead of crowding it.
const (
	KindApplication = "application"
	KindPlatform    = "platform"
	KindJob         = "job"
)

// cronJobRun matches the suffix Kubernetes gives a CronJob's Job: the
// scheduled time in minutes since the epoch (8 digits or more).
var cronJobRun = regexp.MustCompile(`-\d{8,}$`)

// platformNames are service names that are infrastructure, not an
// application a team ships: telemetry, ingress, operators, workflow engines,
// search, secrets and Kubernetes controllers. A name matches when it is the
// word itself or starts with it followed by a hyphen ("loki" and
// "loki-gateway", never "lokimotive"). One place to extend.
var platformNames = []string{
	// Telemetry and observability stacks.
	"loki", "promtail", "prometheus", "grafana", "alloy", "tempo", "mimir",
	"pyroscope", "artemis", "beyla", "otel", "opentelemetry", "jaeger", "fluent-bit", "fluentd",
	// Workflow engine and search engine with their helpers.
	"temporal", "solr", "zookeeper",
	// Ingress, gateways and mesh.
	"nginx-gateway", "ngf", "ingress-nginx", "traefik", "istiod", "linkerd", "cilium", "calico", "metallb",
	// Secrets, certificates, scaling, delivery.
	"cert-manager", "external-secrets", "vault", "openbao", "keda", "argocd",
	// Cluster components.
	"kubernetes", "coredns", "kube", "metrics-server", "longhorn",
	// Cloud provider add-ons (EKS, AKS, GKE).
	"aws-node", "aws-load-balancer-controller", "ebs-csi", "efs-csi", "cluster-autoscaler", "karpenter", "eks-pod-identity-agent",
}

// platformSubstrings are markers anywhere in a name: every operator is
// platform whatever it operates (redis-operator, solr-operator-zookeeper-operator).
var platformSubstrings = []string{"operator"}

// platformNamespaces are namespaces that hold platform components only.
// A service in one of them is platform even when its name says nothing.
var platformNamespaces = []string{
	"kube-system", "kube-public", "kube-node-lease",
	"monitoring", "logging", "observability", "telemetry",
	"cert-manager", "external-secrets", "ingress-nginx", "nginx-gateway", "nginx-gateway-fabric",
	"keda", "argocd", "temporal", "solr", "loki", "longhorn-system", "artemis", "artemis-hub", "artemis-system",
}

// platformNamespacePrefixes catches families of namespaces ("kube-flannel").
var platformNamespacePrefixes = []string{"kube-", "monitoring-"}

// cacheSuffixes name a cache that belongs to the component before them
// (loki-chunks-cache, loki-results-cache).
var cacheSuffixes = []string{"-chunks-cache", "-results-cache", "-index-cache", "-cache", "-memcached"}

func platformName(name string) bool {
	name = strings.ToLower(name)
	for _, marker := range platformSubstrings {
		if strings.Contains(name, marker) {
			return true
		}
	}
	for _, base := range platformNames {
		if name == base || strings.HasPrefix(name, base+"-") {
			return true
		}
	}
	for _, suffix := range cacheSuffixes {
		if base := strings.TrimSuffix(name, suffix); base != name && base != "" && platformName(base) {
			return true
		}
	}
	return false
}

func platformNamespace(namespace string) bool {
	namespace = strings.ToLower(namespace)
	if namespace == "" {
		return false
	}
	for _, ns := range platformNamespaces {
		if namespace == ns {
			return true
		}
	}
	for _, prefix := range platformNamespacePrefixes {
		if strings.HasPrefix(namespace, prefix) {
			return true
		}
	}
	return false
}

// ServiceKind says what a service is: "job" for a CronJob run, "platform"
// for infrastructure (by name, or by living in a platform namespace) and
// "application" for the rest.
func ServiceKind(name, namespace string) string {
	switch {
	case cronJobRun.MatchString(name):
		return KindJob
	case platformName(name), platformNamespace(namespace):
		return KindPlatform
	default:
		return KindApplication
	}
}

// ServiceGroup is the name runs of one CronJob share: the Job's name without
// its scheduled-time suffix. Any other name is its own group.
func ServiceGroup(name string) string {
	if base := cronJobRun.ReplaceAllString(name, ""); base != "" {
		return base
	}
	return name
}

// longPollSpanRegex matches operations that wait for work by design, for a
// PromQL "span_name!~" matcher (anchored by Prometheus, case-insensitive):
// Temporal and Nexus task-queue polls, Kubernetes-style watches, routes
// named long-poll or subscribe, and Spring Integration's polling endpoints
// (a scheduler loop, one empty span per tick).
const longPollSpanRegex = `(?i:.*(Poll[A-Za-z]*TaskQueue|PollNexus[A-Za-z]*|/watch|[?&]watch=|long-?poll|/subscribe|AbstractPollingEndpoint).*)`

// probeSpanRegex matches scanner traffic: dotfiles, CMS and PHP paths,
// well-known admin leaks, and methods an application does not serve.
const probeSpanRegex = `(?i:.*(/[.](env|git|aws|ssh|svn|htaccess|htpasswd|ds_store)|/wp-|wordpress|phpmyadmin|[.]php|cgi-bin|/admin/config|/server-status|/actuator/env|/hnap1|boaform).*|(CONNECT|PROPFIND)( .*)?)`

var (
	longPollMatcher = regexp.MustCompile(`^(?:` + longPollSpanRegex + `)$`)
	probeMatcher    = regexp.MustCompile(`^(?:` + probeSpanRegex + `)$`)
)

// LongPollOperation reports whether a span name is a long poll, which waits
// on purpose and must not count towards latency.
func LongPollOperation(span string) bool { return longPollMatcher.MatchString(span) }

// ProbeOperation reports whether a span name looks like a scanner probe.
func ProbeOperation(span string) bool { return probeMatcher.MatchString(span) }

// latencyExclusions are the matchers every service-level latency leaves out:
// long polls and probes.
func latencyExclusions() []string {
	return []string{`span_name!~` + quote(longPollSpanRegex), `span_name!~` + quote(probeSpanRegex)}
}

// errorExclusions are the matchers a service's error rate leaves out:
// probes only, since a scanner's 404 is not the application failing.
func errorExclusions() []string {
	return []string{`span_name!~` + quote(probeSpanRegex)}
}

// jobRunPattern matches a CronJob group's own name and every run of it
// (name-<scheduled time>), for an anchored RE2 matcher. The group is escaped:
// ValidLabel lets dots through.
func jobRunPattern(group string) string {
	return regexp.QuoteMeta(group) + "(?:-[0-9]{8,})?"
}

// serviceLabelFor is serviceLabel, matching every run when service is a
// merged CronJob group.
func serviceLabelFor(service string, group bool) string {
	if group {
		return "service_name=~" + quote(jobRunPattern(service))
	}
	return serviceLabel(service)
}

// traceServiceCond is the TraceQL condition on the service name, with the
// same group rule as serviceLabelFor.
func traceServiceCond(service string, group bool) string {
	if group {
		return "resource.service.name =~ " + quote(jobRunPattern(service))
	}
	return "resource.service.name = " + quote(service)
}

// isJobGroup says whether name is the merged row of a CronJob's runs in the
// Overview: runs of it answered requests during the range. A name that is
// itself a run is not. A failed read is "no": the exact match then answers as
// it did before. It asks for the runs alone: reading the whole Overview for
// it held a week's service page back 5-20 s (2026-12-23).
func (s *Service) isJobGroup(ctx context.Context, w Workspace, r Range, name string) bool {
	if name == "" || cronJobRun.MatchString(name) {
		return false
	}
	key := fmt.Sprintf("job-group|%s|%s|%s", w.Key(), r.Key, name)
	if value, ok := s.cached(key); ok {
		return value.(bool)
	}
	runs := "service_name=~" + quote(regexp.QuoteMeta(name)+"-[0-9]{8,}")
	samples, err := s.q.Query(ctx, fmt.Sprintf("count(last_over_time(%s%s[%s]))", callsMetric, apmSelector(w, runs), promDuration(r.Duration)), s.endOf(r))
	if err != nil {
		return false
	}
	group := len(samples) > 0 && samples[0].Value > 0
	s.remember(key, group)
	return group
}
