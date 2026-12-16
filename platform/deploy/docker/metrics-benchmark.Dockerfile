# syntax=docker/dockerfile:1
FROM artemis-metrics:phase3 AS service

FROM rust:1.99.1-slim-bookworm@sha256:ed2c95ca377d6571b124b05e75e01207973ded639dce7d5542eb7bcd797e32aa AS allocation-builder
WORKDIR /workspace
COPY . .
RUN cargo build --release --locked -p artemis-metrics --features allocation-stats

FROM service AS allocation-service
COPY --from=allocation-builder /workspace/target/release/artemis-metrics /usr/local/bin/artemis-metrics

FROM debian:bookworm-slim@sha256:99c0b25c46d0214d5a2091092e7908907dcaecd6a962cde0ac700acee222b6f3 AS victoria-service
RUN mkdir -p /var/lib/artemis && chown 65532:65532 /var/lib/artemis && chmod 0700 /var/lib/artemis
COPY --from=victoriametrics/victoria-metrics:v1.155.0@sha256:f60dc268b54ecf87f6e09d740c2b732838aa9193090cc741417c9f6386a130df /victoria-metrics-prod /usr/local/bin/victoria-metrics
USER 65532:65532
STOPSIGNAL SIGTERM
ENTRYPOINT ["victoria-metrics"]
