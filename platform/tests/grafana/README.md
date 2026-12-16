# RUM backend integration in Grafana

Run `make grafana-rum-test` from the repository root. It requires Docker, Go with
automatic toolchain installation enabled, and OpenSSL. The test builds the locked
Rust `rum-runtime` target and a static Linux plugin binary for Docker's detected
arm64/amd64 architecture. Grafana and the Python seed helper use pinned images.
The backend uses the repository's pinned Grafana SDK and minimum Go toolchain.

The fixture uses real Grafana 13.3.0 users, organization context, encrypted
`secureJsonData`, plugin RPC resources and verified HTTPS requests to the actual
Rust RUM service. It seeds two tenants and two projects per tenant using public
ingestion, then checks session continuation, merged timelines, errors, groups,
group sessions and releases. Negative cases cover anonymous/cross-organization
access, role/login grants, unauthorized aliases, incoming scope/URL/token
controls, mutations and mismatched stored credentials. Separate clients verify
that missing CA trust and a mismatched Docker DNS name fail closed.

Only Grafana's HTTP port is published, on a random `127.0.0.1` port. RUM has no
published ports and joins only an internal network, with three separate private
state volumes and explicit storage initialization. Grafana also joins an
invocation-specific host-facing bridge because Docker does not publish ports
from internal bridges; outbound masquerading on that bridge is disabled.
Unsigned loading is enabled only for `artemis-rum-app` in this ephemeral Grafana
container. No host/global Grafana settings are changed.

The generated manifest and JavaScript module are an **internal loading stub**.
They do not implement or validate the application's frontend. Signing,
production packaging, browser UI behavior, cross-version compatibility and
performance remain separate gates. This is an internal fixture, not a pilot.

`artifacts/rum-grafana/` contains the plugin binary/stub, image/build logs,
sanitized runtime logs and `result.json`. Reader credentials are generated per
invocation, sent through Grafana's secure-settings API, checked absent from
settings responses and runtime logs, and never stored in the artifact report.
Temporary TLS keys and configuration are removed. The test removes only its own
containers, networks and state volumes on success or failure; it does not prune
other Docker resources. `--skip-build` is available on the Python runner when
iterating against the already-built local test image.
