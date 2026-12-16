# Artemis

An observability platform: collect, store, query and look at metrics, logs,
traces, profiles, real-user monitoring and security signals.

| Folder | What it is |
| --- | --- |
| [`platform/`](platform) | The Artemis platform in Rust: gateway, metrics, traces, logs and profiles stores, the collector agent (`artemis-agent`), eBPF profiler, RUM intake and the web/mobile/Flutter RUM SDKs |
| [`sensor/`](sensor) | Artemis Sensor: Rust + eBPF node agent for Kubernetes, Linux VMs and Windows hosts (metrics, logs, traces, profiles, network flows, security), with its controller and Helm charts |
| [`insight/`](insight) | Artemis Insight: the web app (Go API + React) for monitoring and for managing sensors, workspaces, users and teams. Password and OIDC sign-in |
| [`mobile-sdk/`](mobile-sdk) | Artemis Mobile: RUM, crashes and session replay SDKs for Android (with Gradle plugin), iOS and React Native |
| [`rw-bridge/`](rw-bridge) | Prometheus remote-write 2.0 → 1.0 bridge |

Each folder keeps its own README, build files and LICENSE.

Host names, registries and package ids use placeholders (`example.com`,
`registry.example.com`, `com.example.artemis`); set your own before building
or deploying.
