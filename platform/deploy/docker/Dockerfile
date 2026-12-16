# syntax=docker/dockerfile:1
FROM rust:1.99.1-slim-bookworm@sha256:ed2c95ca377d6571b124b05e75e01207973ded639dce7d5542eb7bcd797e32aa AS development
RUN rustup component add clippy rustfmt \
    && apt-get update \
    && apt-get install -y --no-install-recommends python3 \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /workspace
COPY . .
CMD ["cargo", "check", "--workspace", "--locked"]

FROM development AS test
CMD ["sh", "-ec", "cargo fmt --all --check && cargo clippy --workspace --all-targets --all-features --locked -- -D warnings && cargo test --workspace --all-features --locked && cargo build --workspace --locked && python3 tests/integration/smoke.py target/debug/artemis-agent && python3 tests/integration/agent_metrics_spool.py target/debug/artemis-agent && python3 tests/integration/agent_log_spool.py target/debug/artemis-agent && python3 tests/integration/agent_kubernetes_logs.py target/debug/artemis-agent && python3 tests/integration/agent_trace_spool.py target/debug/artemis-agent && python3 tests/integration/gateway_smoke.py target/debug/artemis-gateway && python3 tests/integration/metrics_smoke.py target/debug/artemis-metrics && python3 tests/integration/metrics_mixed.py target/debug/artemis-metrics && python3 tests/integration/traces_smoke.py target/debug/artemis-traces && python3 tests/integration/logs_smoke.py target/debug/artemis-logs && python3 tests/integration/profiles_smoke.py target/debug/artemis-profiles"]

FROM development AS benchmark
CMD ["python3", "benchmarks/environment.py"]

FROM development AS metrics-integration
RUN apt-get update \
    && apt-get install -y --no-install-recommends python3-venv \
    && rm -rf /var/lib/apt/lists/* \
    && python3 -m venv /opt/test-venv \
    && /opt/test-venv/bin/pip install --no-cache-dir -r tests/compatibility/requirements.txt

FROM development AS builder
RUN cargo build --release --locked --workspace

FROM builder AS codec-benchmark
RUN cargo build --release --locked -p artemis-metrics --example compression
CMD ["/workspace/target/release/examples/compression"]

FROM builder AS runtime-layout
RUN install -d -m 0700 -o 65532 -g 65532 /runtime-data

FROM gcr.io/distroless/cc-debian13:nonroot@sha256:cc66d222f0a7ec996b78a99fe76a969bc80b539a5016ad866c14d1949bc6d0ab AS runtime-base
WORKDIR /app

FROM runtime-base AS gateway-runtime
COPY --from=builder /workspace/target/release/artemis-gateway /usr/local/bin/artemis-gateway
COPY configs/gateway.example.toml /etc/artemis/gateway.example.toml
USER 65532:65532
EXPOSE 4318
STOPSIGNAL SIGTERM
HEALTHCHECK --interval=5s --timeout=4s --start-period=3s --retries=3 \
    CMD ["artemis-gateway", "--config", "/etc/artemis/gateway.toml", "--healthcheck"]
ENTRYPOINT ["artemis-gateway"]
CMD ["--config", "/etc/artemis/gateway.toml"]

FROM metrics-integration AS pipeline-benchmark
COPY --from=builder /workspace/target/release/artemis-agent /usr/local/bin/artemis-agent
CMD ["/opt/test-venv/bin/python", "benchmarks/ingestion.py", "/usr/local/bin/artemis-agent"]

FROM metrics-integration AS traces-integration
RUN /opt/test-venv/bin/pip install --no-cache-dir -r tests/compatibility/requirements-traces.txt
COPY --from=builder /workspace/target/release/artemis-traces /usr/local/bin/artemis-traces

FROM traces-integration AS agent-traces-integration
COPY --from=builder /workspace/target/release/artemis-agent /workspace/target/release/artemis-gateway /usr/local/bin/
CMD ["/opt/test-venv/bin/python", "tests/integration/agent_traces.py", "/usr/local/bin"]

FROM traces-integration AS metrics-otlp-grpc-integration
COPY --from=builder /workspace/target/release/artemis-agent /workspace/target/release/artemis-gateway /workspace/target/release/artemis-metrics /usr/local/bin/
CMD ["/opt/test-venv/bin/python", "tests/integration/metrics_otlp_grpc.py", "/usr/local/bin"]

FROM traces-integration AS logs-integration
COPY --from=builder /workspace/target/release/artemis-logs /usr/local/bin/artemis-logs

FROM development AS profiles-integration
COPY --from=builder /workspace/target/release/artemis-profiles /usr/local/bin/artemis-profiles

FROM python:3.11-slim-bookworm@sha256:a83ba18aef0f865b1a4a611c2cf460fe446f2795673bbb9fe43be570439e3b39 AS operations-test
WORKDIR /workspace
COPY tests/integration tests/integration
COPY tests/kubernetes tests/kubernetes
COPY scripts scripts
COPY --from=builder ["/workspace/target/release/artemis-metrics", "/workspace/target/release/artemis-traces", "/workspace/target/release/artemis-logs", "/workspace/target/release/artemis-profiles", "/opt/artemis/"]
USER 65532:65532

FROM python:3.11-slim-bookworm@sha256:a83ba18aef0f865b1a4a611c2cf460fe446f2795673bbb9fe43be570439e3b39 AS agent-spool-integration
WORKDIR /workspace
COPY tests/integration/agent_metrics_spool.py tests/integration/metrics_smoke.py tests/integration/
COPY --from=builder /workspace/target/release/artemis-agent /opt/artemis/artemis-agent
USER 65532:65532

FROM runtime-base AS metrics-runtime
COPY --from=runtime-layout --chown=65532:65532 --chmod=0700 /runtime-data /var/lib/artemis
COPY --from=builder /workspace/target/release/artemis-metrics /usr/local/bin/artemis-metrics
COPY configs/metrics.example.toml /etc/artemis/metrics.example.toml
USER 65532:65532
EXPOSE 9009
STOPSIGNAL SIGTERM
HEALTHCHECK --interval=5s --timeout=4s --start-period=3s --retries=3 \
    CMD ["artemis-metrics", "--config", "/etc/artemis/metrics.toml", "--healthcheck"]
ENTRYPOINT ["artemis-metrics"]
CMD ["--config", "/etc/artemis/metrics.toml"]

FROM runtime-base AS traces-runtime
COPY --from=runtime-layout --chown=65532:65532 --chmod=0700 /runtime-data /var/lib/artemis
COPY --from=builder /workspace/target/release/artemis-traces /usr/local/bin/artemis-traces
COPY configs/traces.example.toml /etc/artemis/traces.example.toml
USER 65532:65532
EXPOSE 9011 4317
STOPSIGNAL SIGTERM
HEALTHCHECK --interval=5s --timeout=4s --start-period=3s --retries=3 \
    CMD ["artemis-traces", "--config", "/etc/artemis/traces.toml", "--healthcheck"]
ENTRYPOINT ["artemis-traces"]
CMD ["--config", "/etc/artemis/traces.toml"]

FROM runtime-base AS logs-runtime
COPY --from=runtime-layout --chown=65532:65532 --chmod=0700 /runtime-data /var/lib/artemis
COPY --from=builder /workspace/target/release/artemis-logs /usr/local/bin/artemis-logs
COPY configs/logs.example.toml /etc/artemis/logs.example.toml
USER 65532:65532
EXPOSE 9013 4319
STOPSIGNAL SIGTERM
HEALTHCHECK --interval=5s --timeout=4s --start-period=3s --retries=3 \
    CMD ["artemis-logs", "--config", "/etc/artemis/logs.toml", "--healthcheck"]
ENTRYPOINT ["artemis-logs"]
CMD ["--config", "/etc/artemis/logs.toml"]

FROM runtime-base AS profiles-runtime
COPY --from=runtime-layout --chown=65532:65532 --chmod=0700 /runtime-data /var/lib/artemis
COPY --from=builder /workspace/target/release/artemis-profiles /usr/local/bin/artemis-profiles
COPY configs/profiles.example.toml /etc/artemis/profiles.example.toml
USER 65532:65532
EXPOSE 9015
STOPSIGNAL SIGTERM
HEALTHCHECK --interval=5s --timeout=4s --start-period=3s --retries=3 \
    CMD ["artemis-profiles", "--config", "/etc/artemis/profiles.toml", "--healthcheck"]
ENTRYPOINT ["artemis-profiles"]
CMD ["--config", "/etc/artemis/profiles.toml"]

FROM runtime-base AS rum-runtime
COPY --from=runtime-layout --chown=65532:65532 --chmod=0700 /runtime-data /var/lib/artemis/rum
COPY --from=runtime-layout --chown=65532:65532 --chmod=0700 /runtime-data /var/lib/artemis/rum-ledger
COPY --from=runtime-layout --chown=65532:65532 --chmod=0700 /runtime-data /var/lib/artemis/rum-anchor
COPY --from=builder /workspace/target/release/artemis-rum /usr/local/bin/artemis-rum
COPY configs/rum.example.toml /etc/artemis/rum.example.toml
USER 65532:65532
EXPOSE 9020 9021
STOPSIGNAL SIGTERM
HEALTHCHECK --interval=5s --timeout=4s --start-period=3s --retries=3 \
    CMD ["artemis-rum", "--config", "/etc/artemis/rum.toml", "--healthcheck"]
ENTRYPOINT ["artemis-rum"]
CMD ["--config", "/etc/artemis/rum.toml"]

FROM runtime-base AS runtime
COPY --from=builder /workspace/target/release/artemis-agent /usr/local/bin/artemis-agent
COPY configs/agent.docker.toml /etc/artemis/agent.toml
USER 65532:65532
EXPOSE 8080
STOPSIGNAL SIGTERM
HEALTHCHECK --interval=10s --timeout=4s --start-period=5s --retries=3 \
    CMD ["artemis-agent", "--config", "/etc/artemis/agent.toml", "--healthcheck"]
ENTRYPOINT ["artemis-agent"]
CMD ["--config", "/etc/artemis/agent.toml"]
