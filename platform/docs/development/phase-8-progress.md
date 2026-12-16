# Phase 8 local production controls

| Gate | Verified evidence |
| --- | --- |
| TLS and identity | The gateway serves TLS 1.2/1.3 with bounded connections and deadlines for handshakes and headers. A native test verifies the connection cap, timeout release and authenticated forwarding. The Kubernetes run checked private-CA agent export, rejected invalid trust and hostname, and rejected plaintext on the TLS port. |
| Workload isolation | Kind 0.33.0 with Kubernetes 1.37.0 ran the six services under restricted Pod Security, with ClusterIP services, resource limits, Secret configuration and default-deny network policies. An unlabeled pod resolved DNS and was denied TCP access to the gateway and metrics service. |
| Durable deployment | The Kubernetes drill verified both tenants through the four backend APIs after StatefulSet pod replacement and matched all PVC UIDs. Scaling metrics to zero produced a gateway 502 while beta trace writes and reads continued. The original metrics data returned when the pod recovered. |
| Backup and failure | The restore drill recovered a checkpoint record and a later WAL record for each backend on macOS and Linux arm64. It rejected a live lock, mismatched kind, occupied destination, checksum corruption and a symlink. Linux fault tests checked SIGKILL, torn tails and both append and checkpoint ENOSPC for all four release binaries. |
| Load | Five Kubernetes cases verified 2,560 successful writes and 2,044 explicit throttling responses. Each accepted record was independently read back. [Load results and raw data](../../benchmarks/results/phase8-kubernetes-linux-arm64-20261109/README.md) |
| Dependency and image review | RustSec reported zero vulnerability advisories for the 296-package lockfile. Trivy 0.76.2 scanned the six Linux arm64 runtime images using its November 9 database. Each Distroless image reported zero High/Critical findings, 34 Medium and 12 Low. |

The deployment is a private, single-node validation. Gateway-to-backend HTTP stays on the policy-restricted network. A real production rollout still needs its own CNI policy checks, trust and secret configuration, capacity budgets and recovery objectives. Certificate and credential changes use planned pod restarts. See [deployment instructions](../../deploy/kubernetes/README.md) and the [security ledger](../../SECURITY.md).

## Mixed-signal backend outage drill

A new Kind 0.33.0 cluster ran Kubernetes 1.37.0 and the current Artemis
release images on Colima Linux ARM64, kernel 6.8.0-117-generic. The test
scaled one backend at a time to zero and sent traffic from two tenants with
24 workers. Gateway routes to unavailable backends returned HTTP 502. The
private profiles endpoint lost DNS resolution. All 4,096 acknowledged writes
were verified by readback before, during or after the outages. The run replayed
the affected payloads after recovery, checked previously accepted data again,
and verified new pod UIDs and unchanged PVCs.

| Backend offline | Healthy writes during outage | Writes after recovery | Time to Ready and DNS | Highest healthy-route p95 ACK before / during |
| --- | ---: | ---: | ---: | ---: |
| Metrics | 192 | 320 | 2.90 s | 43.95 / 463.16 ms |
| Traces | 448 | 64 | 3.10 s | 45.28 / 330.70 ms |
| Logs | 448 | 64 | 3.42 s | 48.10 / 386.41 ms |
| Profiles | 448 | 64 | 3.22 s | 59.43 / 138.42 ms |

Recovery timing starts when the runner requests one replica. ACK latency
measures each successful client attempt. In this baseline, gateway routes for
each tenant shared an export queue. Retries to a failed upstream could delay
healthy routes. This drill measures short bursts on one local node. It also exposed
explicit HTTP 503 pre-admission rejections alongside 429 throttling. The test
runner retries only the identified admission responses and records every
attempt. Reproduction steps are in the [deployment guide](../../deploy/kubernetes/README.md#disposable-local-validation).
Raw evidence is under `artifacts/phase8-resilience`.

### Per-signal gateway queues

The gateway now reserves admission capacity for each configured signal when the
tenant's limits permit it. OTLP metrics and Remote Write share a worker, and
traces and logs each have their own worker. Byte and rate limits still apply
across the tenant. A regression test fills metrics admission while its upstream
is stalled and verifies that traces for the same tenant still complete.

Two repeats in a disposable Kind cluster used the same backend and agent
images with the revised gateway. Each run verified 4,096 acknowledged writes
by readback and passed the four outage and recovery cases.

| Backend offline | Highest healthy-route p95 ACK, baseline | First repeat | Second repeat |
| --- | ---: | ---: | ---: |
| Metrics | 463.2 ms | 5,048.3 ms | 47.6 ms |
| Traces | 330.7 ms | 47.5 ms | 53.2 ms |
| Logs | 386.4 ms | 46.5 ms | 55.1 ms |
| Profiles | 138.4 ms | 48.2 ms | 44.0 ms |

Four successful beta trace requests took about five seconds during the first
metrics outage. The second run did not reproduce that latency. The cause
remains undetermined. Raw evidence is under `artifacts/gateway-signal-queues`.
