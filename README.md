<p align="center">
  <img src="docs/images/hero.jpg" alt="Artemis Insight. Don't just see it break, see where it starts. One observability platform for your services, servers, apps and users, running on your own infrastructure." width="100%">
</p>

<h3 align="center">
  <a href="https://artemis-insight.vercel.app/demo">Try the live demo</a>
  &nbsp;·&nbsp;
  <a href="#get-artemis">Get a license</a>
</h3>

<p align="center">No sign-up. The demo runs on made-up data, and any username and password sign in.</p>

---

## Something is broken. Now what?

An alert fires. Five services turn red. Metrics are in one tool, logs in
another, traces in a third, and everyone is guessing which failure caused the
others.

**Artemis puts it on one screen and points to where the trouble most likely
starts**, with how far it has spread, when it began, and whether a release came
just before it.

![The root cause panel on Artemis Insight home: the failing service, its blast radius, a timeline of releases, alerts and errors, and the failing part of the service map](docs/images/root-cause.gif)

## From alert to fix

<table>
<tr>
<td width="50%" valign="top">
<h3>See how failures spread</h3>
<p>A live map of every service, database, cache and external API, with the failing calls in red.</p>
<img src="docs/images/map.jpg" alt="Service map with failing calls in red">
</td>
<td width="50%" valign="top">
<h3>Own the incident</h3>
<p>Open it from the problem itself, assign an owner, and track time to acknowledge and time to resolve.</p>
<img src="docs/images/incidents.jpg" alt="Incidents with severity, owner and time to resolve">
</td>
</tr>
<tr>
<td width="50%" valign="top">
<h3>Fix errors, not noise</h3>
<p>Repeated errors are grouped into issues, with how often they happen and which service raised them.</p>
<img src="docs/images/errors.jpg" alt="Error inbox grouping errors into issues">
</td>
<td width="50%" valign="top">
<h3>Search every log</h3>
<p>Filter by service, level and namespace, spot patterns, and jump from a log line to its trace.</p>
<img src="docs/images/logs.jpg" alt="Log explorer with volume chart and filters">
</td>
</tr>
<tr>
<td width="50%" valign="top">
<h3>Keep your promises</h3>
<p>SLOs show how much error budget is left and which service is burning it.</p>
<img src="docs/images/slos.jpg" alt="SLO page with error budgets per service">
</td>
<td width="50%" valign="top">
<h3>Know your databases</h3>
<p>Connections, latency and slow queries, with findings that say what to do next.</p>
<img src="docs/images/databases.jpg" alt="Database page with findings and suggested actions">
</td>
</tr>
<tr>
<td width="50%" valign="top">
<h3>Watch your mobile apps</h3>
<p>Crashes, ANRs, slow starts, failed calls and session replay for Android, iOS and React Native.</p>
<img src="docs/images/mobile.jpg" alt="Mobile apps page with crash-free sessions">
</td>
<td width="50%" valign="top">
<h3>Put risk in order</h3>
<p>Vulnerabilities, misconfigurations and threats, ranked by what to do first.</p>
<img src="docs/images/security.jpg" alt="Security page ranking findings by priority">
</td>
</tr>
</table>

Also inside: traces, continuous profiling, hosts and Kubernetes, network flows,
web real-user monitoring, uptime checks, monitors, dashboards, notebooks and
detection rules.

## Why teams pick Artemis

| | |
| --- | --- |
| **Your data stays with you** | You run it on your own infrastructure, so telemetry does not have to leave it. |
| **Start without touching code** | The eBPF agent sees HTTP, PostgreSQL, MySQL, Redis and Kafka requests with no change to your application. |
| **One agent on each host** | On Kubernetes and Linux VMs: metrics, logs, traces, profiles, network flows and security events. On Windows: host and IIS metrics, request logs and the Event Log. |
| **No third-party mobile SDK** | Artemis has its own SDKs for Android, iOS and React Native, built on OpenTelemetry. |
| **Open standards** | OpenTelemetry and Prometheus remote write go in. Existing Grafana can read the stores through the supported query APIs. |
| **Ready for your teams** | Single sign-on (OIDC), roles, teams and per-workspace access. |

## Get Artemis

Artemis is commercial, proprietary software. Running it, changing it or offering
it to others needs written permission from the copyright holder.

**To ask about a license, a pilot or a walkthrough, contact
[@rianovski](https://github.com/rianovski).**

---

## For developers

<details>
<summary><b>How it fits together</b></summary>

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
| [`sensor/`](sensor/README.md) | The node agent, with its Helm charts | Rust, eBPF |
| [`mobile-sdk/`](mobile-sdk) | SDKs for [Android](mobile-sdk/android/README.md), [iOS](mobile-sdk/ios/README.md) and [React Native](mobile-sdk/react-native/README.md) | Kotlin, Swift, TypeScript |
| [`rw-bridge/`](rw-bridge/README.md) | Translates Prometheus remote write 2.0 to 1.0 for a VictoriaMetrics store | Rust |
| [`website/`](website/README.md) | The marketing site | HTML, CSS, JavaScript, Three.js |

</details>

<details>
<summary><b>Run it</b> (needs written permission, see the license)</summary>

The web app with demo data, on Node 22:

```bash
cd insight/web
npm ci
VITE_DEMO=1 npm run dev     # http://localhost:5173
```

The web app with its server, on Docker:

```bash
cd insight
cp .env.example .env
# In .env, set POSTGRES_PASSWORD, ARTEMIS_ADMIN_PASSWORD
# and ARTEMIS_ENCRYPTION_KEY (openssl rand -base64 32)
docker compose up --build   # http://localhost:8080
```

The monitoring pages stay empty until `ARTEMIS_QUERY_URL` points at a hub. See
the [Insight settings](insight/README.md#settings).

The collector agent, on Docker (also uses port 8080):

```bash
cd platform
make up
curl --fail http://127.0.0.1:8080/readyz
make down
```

The stores on Kubernetes: see the
[Helm chart](platform/deploy/helm/artemis/README.md).

Host names, registries and package ids in this repository are placeholders
(`example.com`, `registry.example.com`, `com.example.artemis`). Set your own
before you build or deploy.

</details>

<details>
<summary><b>Tests</b></summary>

| Folder | Command |
| --- | --- |
| `insight/web` | `npm run typecheck && npm test` |
| `insight/api` | `go test ./...` |
| `platform` | `make check && make test` |
| `sensor` | `cargo test` |
| `rw-bridge` | `cargo test` |

Pull requests run the `insight/web` checks only.

</details>

## License

Copyright (c) 2026 Moh. Ferian Fakhrul Zain. All rights reserved. See
[LICENSE](LICENSE). Third-party code keeps its own license.
