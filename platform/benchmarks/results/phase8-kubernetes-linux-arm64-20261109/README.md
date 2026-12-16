# Mixed-signal load on Kubernetes

The November 9, 2026 UTC validation ran on Kind 0.33.0, Kubernetes 1.37.0 and Colima 0.10.3 with Linux arm64 kernel 6.8.0-117 on an Apple M5. One node ran six Artemis release containers and the test driver. The manifests set one CPU and 512 MiB per backend, one CPU and 256 MiB for the gateway, and 500 millicores and 256 MiB for the agent. The driver used 24 concurrent workers and two tenants in each of five independent write windows.

Each window sent 512 requests and verified 1,280 metrics points, 64 traces, 64 logs and 64 pprof profiles through the read APIs. Metrics, traces and logs went through TLS on the gateway. Profiles used the restricted private backend service. The driver retried explicit 429 responses, then checked every accepted record. The five windows took 1.360–1.439 seconds each. There were 2,044 throttled attempts and all 2,560 intended writes completed successfully.

| Signal | p95 successful ACK median (min–max), ms |
| --- | ---: |
| Metrics | 47.71 (43.09–58.54) |
| Traces | 46.17 (42.93–56.15) |
| Logs | 44.89 (43.26–56.67) |
| Profiles | 2.68 (1.91–6.81) |

Latencies are client round trips for each successful attempt. The write window also includes preceding attempts and their backoff. The CRI observations compare before and after snapshots of CPU counters and memory working sets over the load and verification windows. The test measures short bursts on one local node with synthetic inputs.

The deployment drill verified the agent's TLS exporter, read and write credentials, namespace network policy, and both tenants' data after all four StatefulSet pods were replaced with their original PVCs. A metrics outage returned 502 through the gateway while a beta trace still reached its backend. Metrics and its prior data became available when the pod returned.

See [summary.json](summary.json) and the per-case records. Reproduce with the [Kubernetes validation guide](../../../deploy/kubernetes/README.md).
