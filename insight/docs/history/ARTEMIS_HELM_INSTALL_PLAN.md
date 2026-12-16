# Artemis Sensor: install with one Helm command

Status: draft, awaiting approval (2026-11-02). Nothing here is built.

## Goal

An administrator creates a token in Artemis Insight, and anyone with cluster
access runs:

```bash
helm upgrade --install artemis-sensor oci://registry.example.com/artemis/charts/artemis-sensor \
  -n artemis --create-namespace \
  --set agent.clusterName=<name> --set enroll.token=<token>
```

The result is the Rust agent on every node, with nothing prepared by hand: no
certificate files, no pull secret, no values file. The workspace then appears
in Observability by itself, as it does today.

## What stands in the way today

| Gap | Today |
|---|---|
| Published chart | The newest in the registry is 0.9.0; 0.10.9 exists only on the operator's Mac |
| Chart defaults | `rust.enabled: false`, `flows: off`, `runtime: tetragon`, `profiler: module`, an old image; namespaces are required values |
| Certificate | Signed on the operator's Mac from a CA key kept there, and stored in a Secret the chart does not create |
| Renewal | 90 days, renewed by hand; agents stop sending when it lapses |
| Images and chart | Private registry, so every cluster needs a pull secret. The current credential was noted to expire around 2026-11-07 |

## Design

### Enrollment

1. An administrator creates a token on the Observability Akses tab, naming the
   cluster. It is single-use, expires in 24 hours, and only its hash is stored.
   Each creation and use is audited.
2. A Helm pre-install Job runs `artemis-sensor enroll` from the agent's own image,
   so no extra image is needed. It generates the key inside the cluster, so the
   key never leaves, and sends a CSR with the token.
3. The endpoint checks the token and the cluster name, signs a client
   certificate with CN `unified-agent-<cluster>`, and returns it with the trust
   bundle.
4. The Job writes Secret `unified-collector-tls`. Its RBAC covers that one
   Secret only. If the Secret already exists, the Job does nothing, so
   `helm upgrade` needs no new token.
5. A CronJob renews the certificate before it expires, authenticating with the
   current certificate. No token is needed, and the agent already reloads
   certificates without a restart.

If the Job cannot reach the endpoint, or the token is refused, it prints the
reason and `helm install` fails before any agent is deployed.

### Where signing lives: core-api

The endpoint is a core-api route, reached through a new edge path
`https://platform.example.com/agent/enroll` that requires no client
certificate. Clusters already have to reach that host.

- core-api already has the admin UI, audit trail, Postgres and `Secret()`.
- The hub does not change or restart.
- It signs with a new **intermediate CA**, kept in OpenBao. The root key stays
  offline, and a leak is contained by replacing the intermediate.

Rejected: a signing service in the hub pod (restarts the hub, and tokens would
have to be synchronised from Artemis Insight).

The endpoint is the first unauthenticated route to anything that signs, so it
is rate-limited, accepts only a CSR with the expected CN and client-auth usage,
and issues at most 90-day certificates.

### Images and chart

A new public registry project, `artemis`, holds only the chart and the images it
uses: the agent, Alloy, the scheduler and Tetragon. It contains no secrets, and
no pull secret is needed. If public access is refused, the fallback is a
read-only robot credential set by the chart, which is weaker: every cluster
then holds a shared credential.

### Chart defaults

`rust.enabled: true`, `flows: on`, `runtime: native`, `profiler: native`,
`metricsWrite: remote`, memory limit 512 Mi, `apmNamespaces: "*"`,
`logNamespaces: "*"`, `project` = the cluster name, `environment: default`
(pods override both with labels), and `ebpfApm: false` (Beyla stays opt-in,
because Cortex XDR kills it on some nodes). Loopback host ports are chosen by a
`lookup` of the ports in use, as `install-cluster.py` does.

Existing releases are unaffected if their stored values set these explicitly.
Rendering 0.10.9 and the new chart with each cluster's values must show no
difference other than the version and image locations.

## Phases

Each phase is reported when done.

| # | Work | Done when |
|---|---|---|
| 0 | Read-only checks: the edge's `ssl_verify_depth` accepts an intermediate, the agent sends the chain, how the edge revokes, registry public access is per project, hub headroom for a 30-node cluster | Findings written; plan corrected if any fail |
| 1 | Public registry project; copy images and chart; replace the credential on lab-k3s and demo-prod if it is expiring | An anonymous pull works, and no running pod depends on the old credential |
| 2 | Chart 0.11.0 with the new defaults, published | Render comparison clean for k3s and demo-prod; plain install works with a hand-made Secret on a test cluster |
| 3 | Intermediate CA; tokens table (additive `init_db.py` + `Schema`, `TestSchemaMatchesTheMigration`); endpoint; Akses tab UI | Token flow covered by tests, including reuse, expiry, wrong cluster and a CSR asking for anything else |
| 4 | Edge route (a change to the shared edge, announced first) | Endpoint answers from a cluster, and every other path still requires a client certificate |
| 5 | `artemis-sensor enroll` and `renew`; Job, CronJob and RBAC in chart 0.11.1 | Enrollment and renewal work on a test cluster, renewal without a restart |
| 6 | Install on `tso-demo-shopv2-aks-dev` with the target command; rewrite `INSTALL.md`; `install.sh --token` for VMs | All nodes report and the workspace appears; only the Akses grant is left to do by hand |

Phases 1 and 2 are useful on their own, and phase 1 may be urgent because of the
credential's expiry.

## What one command will still not do

- **Network:** nodes must reach `platform.example.com` and
  `registry.example.com` on 443. Where cluster DNS cannot resolve them,
  `agent.bootstrapNodeDNS=true` is still needed.
- **Beyla:** stays opt-in where an EDR kills it. It needs a SOC exception, or a
  runtime without memfd.
- **Integrations:** PostgreSQL, Redis, RabbitMQ, Kafka and synthetics still need
  targets and credentials.
- **Access:** a team still has to be granted the workspace.
- **Hub capacity:** easy installs make it easy to overload the hub. Phase 0
  measures headroom; adding capacity is a separate job if it is short.

## Decisions needed

1. **A public registry project** for agent images and chart. Recommended. May
   need registry-owner or security approval.
2. **An intermediate CA in OpenBao, signed by core-api**, plus an edge path
   without client certificates. Recommended. This is the security-sensitive
   part, and may need the SOC's review.
