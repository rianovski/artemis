# Artemis

Artemis is an observability platform. It collects metrics, logs, traces,
profiles, real-user monitoring (RUM) and security signals, stores them, and
shows in one web app what is broken and where it most likely started.

**[Open the live demo](https://artemis-insight.vercel.app)**: made-up data, any
username and password sign in.

![Artemis Insight home: open issues, the service where the trouble most likely starts, and a timeline of releases, alerts and errors](docs/images/insight-home.jpg)

| Service Topology | Incidents |
| --- | --- |
| ![Service map with failing calls in red](docs/images/insight-map.jpg) | ![Incident list with severity, owner and time to resolve](docs/images/insight-incidents.jpg) |

## How it fits together

```mermaid
flowchart LR
  infra["Kubernetes, Linux VMs,<br/>Windows hosts"] --> sensor["sensor/<br/>node agent"]
  apps["Android, iOS and<br/>React Native apps"] --> sdk["mobile-sdk/"]
  sensor -->|mTLS| hub["Artemis hub<br/>platform/ stores"]
  sdk -->|OTLP| hub
  hub -->|query results| insight["insight/<br/>API and web app"]
  insight -.->|enrollment, settings| sensor
```

| Folder | What it is | Built with |
| --- | --- | --- |
| [`insight/`](insight/README.md) | The web app: monitoring, incidents, and managing sensors, workspaces, users and teams | Go, React, Postgres |
| [`platform/`](platform/README.md) | The gateway, the metrics, logs, traces and profiles stores, RUM intake, the `artemis-agent` collector, an eBPF profiler, and web, mobile and Flutter RUM SDKs | Rust, eBPF |
| [`sensor/`](sensor/README.md) | The node agent: metrics, logs, traces, profiles, network flows and security events, with its Helm charts | Rust, eBPF |
| [`mobile-sdk/`](mobile-sdk) | RUM, crashes and session replay for [Android](mobile-sdk/android/README.md), [iOS](mobile-sdk/ios/README.md) and [React Native](mobile-sdk/react-native/README.md) | Kotlin, Swift, TypeScript |
| [`rw-bridge/`](rw-bridge/README.md) | Translates Prometheus remote write 2.0 to 1.0 for a VictoriaMetrics store | Rust |

## Try it

### The web app with demo data

Needs Node 22. No server or database.

```bash
cd insight/web
npm ci
VITE_DEMO=1 npm run dev
```

Open http://localhost:5173 and sign in with anything.

### The web app with its server

Needs Docker.

```bash
cd insight
cp .env.example .env
# In .env, set POSTGRES_PASSWORD, ARTEMIS_ADMIN_PASSWORD
# and ARTEMIS_ENCRYPTION_KEY (openssl rand -base64 32)
docker compose up --build
```

Open http://localhost:8080 and sign in as the administrator from `.env`. The
monitoring pages stay empty until `ARTEMIS_QUERY_URL` points at a hub. Every
setting is in the [Insight README](insight/README.md#settings).

### The collector agent

Needs Docker. It also uses port 8080, so stop Insight first.

```bash
cd platform
make up
curl --fail http://127.0.0.1:8080/readyz
make down
```

To run the stores on Kubernetes, see the
[Helm chart](platform/deploy/helm/artemis/README.md).

## Tests

| Folder | Command |
| --- | --- |
| `insight/web` | `npm run typecheck && npm test` |
| `insight/api` | `go test ./...` |
| `platform` | `make check && make test` |
| `sensor` | `cargo test` |
| `rw-bridge` | `cargo test` |

Pull requests run the `insight/web` checks only. Run the others yourself when
you change those folders.

## Before you deploy

Host names, registries and package ids in this repository are placeholders
(`example.com`, `registry.example.com`, `com.example.artemis`). Set your own
before you build or deploy.

## License

Artemis is proprietary, all rights reserved. This is not an open source
project: using, changing, developing or distributing it needs written
permission from the copyright holder. See [LICENSE](LICENSE).

Third-party code keeps its own license. To ask for permission, contact
[@rianovski](https://github.com/rianovski).
