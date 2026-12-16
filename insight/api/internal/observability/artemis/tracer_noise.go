package artemis

import "regexp"

// A second tracer in the same process (dd-trace beside OpenTelemetry, as in
// an app that keeps its Datadog setup while Artemis traces it) posts to its
// own agent, and OpenTelemetry's HTTP instrumentation traces those posts like
// any other call. Where that agent does not exist every post fails, a few a
// second per pod, and the page would show the app's outgoing calls failing,
// a dependency named after the agent and an error issue per method. Those
// calls are the tracer's, not the application's: they are named as a
// telemetry peer, hidden with the platform calls, and kept out of Error
// Tracking and the dependency monitor.

// PeerTelemetry is another tracer's or metrics library's own agent.
const PeerTelemetry = "telemetry"

// tracerAgentPorts are the ports a tracer's agent listens on: Datadog APM
// (8126) and DogStatsD (8125).
var tracerAgentPorts = map[int]bool{8125: true, 8126: true}

// tracerHostPattern matches an agent's host as a graph peer or URL names it.
var tracerHostPattern = regexp.MustCompile(`(?i)^(datadog-agent|dd-agent|datadog)([.-].*)?$`)

// tracerGraphPeerRegex is the same set as a service-graph `server` matcher.
const tracerGraphPeerRegex = `(?i)(datadog-agent|dd-agent|datadog)([.-][^:]*)?(:[0-9]+)?|.*:(8125|8126)`

// tracerMessagePattern finds the agent in an error's operation or message:
// "getaddrinfo ENOTFOUND datadog-agent.datadog.svc.cluster.local",
// "connect ECONNREFUSED 127.0.0.1:8126", "PUT http://datadog-agent…/v0.4/traces".
var tracerMessagePattern = regexp.MustCompile(`(?i)\b(datadog-agent|dd-agent)\b|\b(127\.0\.0\.1|localhost|\[::1\]|::1):(8125|8126)\b`)

// isTracerAgent tells whether a peer's host and port are a tracer's agent.
// A local address counts only on an agent port.
func isTracerAgent(host string, port int) bool {
	if tracerHostPattern.MatchString(host) {
		return true
	}
	return tracerAgentPorts[port] && isLocalHost(host)
}

// tracerNoise tells whether an error issue is a tracer failing to reach its
// own agent.
func tracerNoise(operation, message string) bool {
	return tracerMessagePattern.MatchString(message) || tracerMessagePattern.MatchString(operation)
}

// tracerPeer is how such an agent is named.
func tracerPeer() Peer {
	return Peer{ID: "telemetry-agent", Name: "Tracer agent (another tracer)", Kind: PeerTelemetry}
}

// sumPoints adds up a series' positive counts.
func sumPoints(points []Point) int {
	n := 0
	for _, p := range points {
		if p.V > 0 {
			n += int(p.V + 0.5)
		}
	}
	return n
}
