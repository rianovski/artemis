CARGO ?= cargo
PYTHON ?= python3
COMPOSE = docker compose -f deploy/compose/compose.yaml
METRICS_COMPOSE = docker compose -f deploy/compose/metrics-test.yaml
GATEWAY_COMPOSE = docker compose -f deploy/compose/gateway-test.yaml
TSDB_COMPOSE = docker compose -f deploy/compose/tsdb-test.yaml
TRACES_COMPOSE = docker compose -f deploy/compose/traces-test.yaml
LOGS_COMPOSE = docker compose -f deploy/compose/logs-test.yaml
PROFILES_COMPOSE = docker compose -f deploy/compose/profiles-test.yaml
BENCHMARK_OUTPUT ?= artifacts/metrics-service-run
PROFILER_BENCHMARK_OUTPUT ?= artifacts/profiler-benchmark-run
TRACES_BENCHMARK_OUTPUT ?= artifacts/traces-service-run

.PHONY: check test run docker-test metrics-test gateway-test gateway-tls-test backup-test file-logs-test agent-traces-test tsdb-test metrics-runtime-test metrics-benchmark-build metrics-benchmark metrics-allocation-profile metrics-benchmark-smoke profiler-test profiler-offcpu-test profiler-process-test profiler-benchmark-build profiler-benchmark traces-test traces-benchmark-build traces-benchmark logs-test profiles-test up down benchmark-environment
check:
	$(CARGO) fmt --all --check
	$(CARGO) clippy --workspace --all-targets --all-features --locked -- -D warnings

test:
	$(CARGO) test --workspace --locked
	$(CARGO) build --workspace --locked
	$(PYTHON) tests/integration/smoke.py target/debug/artemis-agent
	$(PYTHON) tests/integration/agent_metrics_spool.py target/debug/artemis-agent
	$(PYTHON) tests/integration/agent_log_spool.py target/debug/artemis-agent
	$(PYTHON) tests/integration/agent_trace_spool.py target/debug/artemis-agent
	$(PYTHON) tests/integration/gateway_smoke.py target/debug/artemis-gateway
	$(PYTHON) tests/integration/metrics_smoke.py target/debug/artemis-metrics
	$(PYTHON) tests/integration/metrics_mixed.py target/debug/artemis-metrics
	$(PYTHON) tests/integration/traces_smoke.py target/debug/artemis-traces
	$(PYTHON) tests/integration/logs_smoke.py target/debug/artemis-logs
	$(PYTHON) tests/integration/profiles_smoke.py target/debug/artemis-profiles

run:
	$(CARGO) run --locked -p artemis-agent -- --config configs/agent.toml

docker-test:
	$(COMPOSE) --profile tools build test
	$(COMPOSE) --profile tools run --rm --no-deps test

metrics-test:
	$(METRICS_COMPOSE) build fixture agent
	@trap '$(METRICS_COMPOSE) logs --no-color; $(METRICS_COMPOSE) down' EXIT; $(METRICS_COMPOSE) up --abort-on-container-exit --exit-code-from test

up:
	$(COMPOSE) up --build --wait artemis-agent

gateway-test:
	$(GATEWAY_COMPOSE) build fixture gateway
	@trap '$(GATEWAY_COMPOSE) logs --no-color; $(GATEWAY_COMPOSE) down' EXIT; $(GATEWAY_COMPOSE) up --abort-on-container-exit --exit-code-from test

gateway-tls-test:
	$(CARGO) build --workspace --locked
	$(PYTHON) tests/integration/gateway_tls.py target/debug/artemis-gateway

backup-test:
	$(CARGO) build --workspace --locked
	$(PYTHON) tests/integration/storage_backup.py target/debug
	$(PYTHON) tests/integration/online_snapshot.py target/debug

file-logs-test:
	$(CARGO) build --workspace --locked
	$(PYTHON) tests/integration/file_logs_export.py target/debug

.PHONY: agent-metrics-spool-test
agent-metrics-spool-test:
	docker build --target agent-spool-integration -t artemis-agent-spool-test:dev -f deploy/docker/Dockerfile .
	docker run --rm --network=none --user=65532:65532 --read-only --cap-drop=ALL --security-opt=no-new-privileges:true --cpus=2 --memory=512m --pids-limit=64 --tmpfs /tmp:size=32m,mode=1777 --tmpfs /fault:uid=65532,gid=65532,mode=0700,size=4m -e ARTEMIS_ENOSPC_ROOT=/fault artemis-agent-spool-test:dev python3 tests/integration/agent_metrics_spool.py /opt/artemis/artemis-agent

.PHONY: agent-runtime-test
agent-runtime-test:
	docker build --target runtime -t artemis-agent:dev -f deploy/docker/Dockerfile .
	$(PYTHON) tests/integration/agent_runtime.py artemis-agent:dev

agent-traces-test:
	docker build --target agent-traces-integration -t artemis-agent-traces-test:dev -f deploy/docker/Dockerfile .
	docker run --rm --network=none --user=65532:65532 --read-only --cap-drop=ALL --security-opt=no-new-privileges:true --cpus=2 --memory=512m --pids-limit=128 --tmpfs /tmp:size=128m,mode=1777 artemis-agent-traces-test:dev

.PHONY: metrics-otlp-grpc-test
metrics-otlp-grpc-test:
	docker build --target metrics-otlp-grpc-integration -t artemis-metrics-otlp-grpc-test:dev -f deploy/docker/Dockerfile .
	docker run --rm --network=none --user=65532:65532 --read-only --cap-drop=ALL --security-opt=no-new-privileges:true --cpus=2 --memory=512m --pids-limit=128 --tmpfs /tmp:size=128m,mode=1777 artemis-metrics-otlp-grpc-test:dev

metrics-runtime-test:
	docker build --target metrics-runtime -t artemis-metrics:phase3 -f deploy/docker/Dockerfile .
	$(PYTHON) tests/integration/metrics_runtime.py artemis-metrics:phase3

tsdb-test:
	$(TSDB_COMPOSE) build fixture metrics gateway
	@trap '$(TSDB_COMPOSE) logs --no-color; $(TSDB_COMPOSE) down' EXIT; $(TSDB_COMPOSE) up --abort-on-container-exit --exit-code-from test

traces-test:
	$(TRACES_COMPOSE) build test traces gateway
	@trap '$(TRACES_COMPOSE) logs --no-color; $(TRACES_COMPOSE) down' EXIT; $(TRACES_COMPOSE) up --abort-on-container-exit --exit-code-from test
	docker run --rm --network=none --user=65532:65532 --read-only --cap-drop=ALL --security-opt=no-new-privileges:true --cpus=1 --memory=256m --pids-limit=64 --tmpfs /tmp:mode=1777,size=32m --tmpfs /fault:uid=65532,gid=65532,mode=0700,size=4m -e ARTEMIS_ENOSPC_ROOT=/fault artemis-traces-fixture:dev python3 tests/integration/traces_smoke.py /usr/local/bin/artemis-traces
	$(PYTHON) tests/integration/traces_runtime.py artemis-traces:phase5

traces-benchmark-build:
	$(TRACES_COMPOSE) build test traces
	docker pull grafana/tempo:3.1.1@sha256:64e2fbd56d9c2b3412a4b430a58ea59e91a670b1e75f920a0c702213ad145044

traces-benchmark:
	$(PYTHON) benchmarks/traces_service.py --output "$(TRACES_BENCHMARK_OUTPUT)"
	$(PYTHON) benchmarks/summarize_traces_service.py "$(TRACES_BENCHMARK_OUTPUT)" > "$(TRACES_BENCHMARK_OUTPUT)/summary.json"

logs-test:
	$(LOGS_COMPOSE) build test logs gateway
	@trap '$(LOGS_COMPOSE) logs --no-color; $(LOGS_COMPOSE) down' EXIT; $(LOGS_COMPOSE) up --abort-on-container-exit --exit-code-from test
	docker run --rm --network=none --user=65532:65532 --read-only --cap-drop=ALL --security-opt=no-new-privileges:true --cpus=1 --memory=256m --pids-limit=64 --tmpfs /tmp:mode=1777,size=32m --tmpfs /fault:uid=65532,gid=65532,mode=0700,size=4m -e ARTEMIS_ENOSPC_ROOT=/fault artemis-logs-fixture:dev python3 tests/integration/logs_smoke.py /usr/local/bin/artemis-logs
	$(PYTHON) tests/integration/logs_runtime.py artemis-logs:phase6

profiles-test:
	@set -e; mkdir -p artifacts; fixtures=$$(mktemp -d "$(CURDIR)/artifacts/profiles-test.XXXXXX"); \
	export ARTEMIS_PROFILES_FIXTURES="$$fixtures"; \
	trap '$(PROFILES_COMPOSE) logs --no-color; $(PROFILES_COMPOSE) down; rm -r "$$fixtures"' EXIT; \
	$(PROFILES_COMPOSE) build profiles test; \
	go run tests/compatibility/profiles_fixture.go "$$fixtures"; chmod 755 "$$fixtures"; \
	$(PROFILES_COMPOSE) up -d --no-build --wait --wait-timeout=45 profiles pyroscope grafana; \
	$(PROFILES_COMPOSE) run --rm --no-deps test
	docker build -f deploy/docker/Dockerfile --target profiles-integration -t artemis-profiles-recovery:dev .
	docker run --rm --network=none --user=65532:65532 --read-only --cap-drop=ALL --security-opt=no-new-privileges:true --cpus=1 --memory=256m --pids-limit=64 --tmpfs /tmp:mode=1777,size=32m --tmpfs /fault:uid=65532,gid=65532,mode=0700,size=2m -e ARTEMIS_ENOSPC_ROOT=/fault artemis-profiles-recovery:dev python3 tests/integration/profiles_smoke.py /usr/local/bin/artemis-profiles
	$(PYTHON) tests/integration/profiles_runtime.py artemis-profiles:phase7

metrics-benchmark-build:
	docker build --target metrics-runtime -t artemis-metrics:phase3 -f deploy/docker/Dockerfile .
	docker build --target victoria-service -t artemis-victoria-benchmark:phase3 -f deploy/docker/metrics-benchmark.Dockerfile .
	$(TSDB_COMPOSE) build fixture

metrics-benchmark: metrics-benchmark-build
	$(PYTHON) benchmarks/metrics_service.py --output "$(BENCHMARK_OUTPUT)"
	$(PYTHON) benchmarks/summarize_metrics_service.py "$(BENCHMARK_OUTPUT)" > "$(BENCHMARK_OUTPUT)/summary.json"

metrics-allocation-profile: metrics-benchmark-build
	docker build --target allocation-service -t artemis-metrics-allocation:phase3 -f deploy/docker/metrics-benchmark.Dockerfile .
	$(PYTHON) benchmarks/metrics_service.py --output "$(BENCHMARK_OUTPUT)" --engines artemis --allocation-profile --artemis-image artemis-metrics-allocation:phase3
	$(PYTHON) benchmarks/summarize_metrics_service.py "$(BENCHMARK_OUTPUT)" > "$(BENCHMARK_OUTPUT)/summary.json"

metrics-benchmark-smoke: metrics-benchmark-build
	$(PYTHON) benchmarks/metrics_service.py --output "$(BENCHMARK_OUTPUT)" --runs 1 --series 64 --epochs 4 --warmup 1 --queries 6

profiler-test:
	docker build --target test -t artemis-profiler-test:phase4 -f deploy/docker/profiler.Dockerfile .
	docker build --target runtime -t artemis-profiler:phase4 -f deploy/docker/profiler.Dockerfile .
	docker run --rm --network=none --read-only --cap-drop=ALL --security-opt=no-new-privileges:true --cpus=2 --memory=512m --pids-limit=64 artemis-profiler-test:phase4 python3 tests/compatibility/profiler_e2e.py --without-capabilities
	docker run --rm --network=none --user=0:0 --read-only --cap-drop=ALL --cap-add=BPF --cap-add=PERFMON --cap-add=SETUID --cap-add=SETGID --security-opt=no-new-privileges:true --cpus=2 --memory=512m --pids-limit=64 artemis-profiler-test:phase4
	$(PYTHON) tests/integration/profiler_namespaces.py
	$(PYTHON) tests/integration/profiler_cancel.py

profiler-offcpu-test:
	docker build --target test -t artemis-profiler-test:offcpu -f deploy/docker/profiler.Dockerfile .
	docker run --rm --network=none --read-only --cap-drop=ALL --security-opt=no-new-privileges:true --cpus=2 --memory=512m --pids-limit=64 artemis-profiler-test:offcpu python3 tests/compatibility/offcpu_e2e.py --without-capabilities
	docker run --rm --network=none --user=0:0 --read-only --cap-drop=ALL --cap-add=BPF --cap-add=PERFMON --cap-add=SETUID --cap-add=SETGID --security-opt=no-new-privileges:true --cpus=2 --memory=512m --pids-limit=64 artemis-profiler-test:offcpu python3 tests/compatibility/offcpu_e2e.py

.PHONY: profiler-pprof-test
profiler-pprof-test:
	docker build --target profile-integration -t artemis-profiler-test:pprof -f deploy/docker/profiler.Dockerfile .
	docker run --rm --network=none --read-only --cap-drop=ALL --cap-add=BPF --cap-add=PERFMON --cap-add=SETUID --cap-add=SETGID --security-opt=no-new-privileges:true --cpus=2 --memory=512m --pids-limit=64 --tmpfs /tmp:size=32m,mode=1777 artemis-profiler-test:pprof

.PHONY: agent-profiles-test
agent-profiles-test:
	docker build --target profile-agent-integration -t artemis-profiler-test:agent -f deploy/docker/profiler.Dockerfile .
	docker run --rm --network=none --read-only --cap-drop=ALL --cap-add=BPF --cap-add=PERFMON --cap-add=SETUID --cap-add=SETGID --security-opt=no-new-privileges:true --cpus=2 --memory=512m --pids-limit=64 --tmpfs /tmp:size=32m,mode=1777 artemis-profiler-test:agent

.PHONY: agent-ebpf-test
agent-ebpf-test:
	docker build --target event-agent-integration -t artemis-profiler-test:agent-events -f deploy/docker/profiler.Dockerfile .
	docker run --rm --network=none --read-only --cap-drop=ALL --cap-add=BPF --cap-add=PERFMON --cap-add=SETUID --cap-add=SETGID --security-opt=no-new-privileges:true --cpus=2 --memory=512m --pids-limit=96 --tmpfs /tmp:size=32m,mode=1777 artemis-profiler-test:agent-events

profiler-process-test:
	docker build --target test -t artemis-profiler-test:process-events -f deploy/docker/profiler.Dockerfile .
	docker run --rm --network=none --read-only --cap-drop=ALL --security-opt=no-new-privileges:true --cpus=2 --memory=512m --pids-limit=64 artemis-profiler-test:process-events python3 tests/compatibility/process_events_e2e.py --without-capabilities
	docker run --rm --network=none --user=0:0 --read-only --cap-drop=ALL --cap-add=BPF --cap-add=PERFMON --cap-add=SETUID --cap-add=SETGID --security-opt=no-new-privileges:true --cpus=2 --memory=512m --pids-limit=64 artemis-profiler-test:process-events python3 tests/compatibility/process_events_e2e.py

.PHONY: profiler-tcp-test
profiler-tcp-test:
	docker build --target test -t artemis-profiler-test:tcp -f deploy/docker/profiler.Dockerfile .
	docker run --rm --network=none --read-only --cap-drop=ALL --security-opt=no-new-privileges:true --cpus=2 --memory=512m --pids-limit=64 artemis-profiler-test:tcp python3 tests/compatibility/tcp_e2e.py --without-capabilities
	docker run --rm --network=none --user=0:0 --read-only --cap-drop=ALL --cap-add=BPF --cap-add=PERFMON --cap-add=SETUID --cap-add=SETGID --security-opt=no-new-privileges:true --cpus=2 --memory=512m --pids-limit=64 artemis-profiler-test:tcp python3 tests/compatibility/tcp_e2e.py

.PHONY: profiler-network-io-test
profiler-network-io-test:
	docker build --target test -t artemis-profiler-test:network-io -f deploy/docker/profiler.Dockerfile .
	docker run --rm --network=none --read-only --cap-drop=ALL --security-opt=no-new-privileges:true --cpus=2 --memory=512m --pids-limit=64 artemis-profiler-test:network-io python3 tests/compatibility/network_io_e2e.py --without-capabilities
	docker run --rm --network=none --user=0:0 --read-only --cap-drop=ALL --cap-add=BPF --cap-add=PERFMON --cap-add=SETUID --cap-add=SETGID --security-opt=no-new-privileges:true --cpus=2 --memory=512m --pids-limit=64 artemis-profiler-test:network-io python3 tests/compatibility/network_io_e2e.py

.PHONY: profiler-dns-test
profiler-dns-test:
	docker build --target test -t artemis-profiler-test:dns -f deploy/docker/profiler.Dockerfile .
	docker run --rm --network=none --read-only --cap-drop=ALL --security-opt=no-new-privileges:true --cpus=2 --memory=512m --pids-limit=64 artemis-profiler-test:dns python3 tests/compatibility/dns_e2e.py --without-capabilities
	docker run --rm --network=none --user=0:0 --read-only --cap-drop=ALL --cap-add=BPF --cap-add=PERFMON --cap-add=SETUID --cap-add=SETGID --security-opt=no-new-privileges:true --cpus=2 --memory=512m --pids-limit=64 artemis-profiler-test:dns python3 tests/compatibility/dns_e2e.py

profiler-benchmark-build:
	docker build --target test -t artemis-profiler-test:phase4 -f deploy/docker/profiler.Dockerfile .
	docker build --target runtime -t artemis-profiler:phase4 -f deploy/docker/profiler.Dockerfile .

profiler-benchmark: profiler-benchmark-build
	$(PYTHON) benchmarks/profiler.py --output "$(PROFILER_BENCHMARK_OUTPUT)"
	$(PYTHON) benchmarks/summarize_profiler.py "$(PROFILER_BENCHMARK_OUTPUT)" > "$(PROFILER_BENCHMARK_OUTPUT)/summary.json"

down:
	$(COMPOSE) down

.PHONY: rum-test
rum-test:
	$(CARGO) test --locked -p artemis-rum
	$(CARGO) build --locked -p artemis-rum -p artemis-traces
	$(PYTHON) tests/integration/rum_tls.py target/debug/artemis-rum
	$(PYTHON) tests/integration/rum_replay.py target/debug/artemis-rum
	npm --prefix sdk/web ci
	npm --prefix sdk/web test
	npm --prefix sdk/web run test:integration
	npm --prefix sdk/web run test:lifecycle
	npm --prefix sdk/web run test:replay

.PHONY: rum-native-test
rum-native-test:
	$(CARGO) build --locked -p artemis-rum -p artemis-traces
	cd sdk/android && ./gradlew --no-daemon :core:test :okhttp:test :lifecycle:assembleRelease :lifecycle:lintRelease :collector-fixture:installDist
	swift test --package-path sdk/ios
	swift build --package-path sdk/ios --product ArtemisRUMCollectorFixture
	$(PYTHON) tests/integration/rum_native.py

benchmark-environment:
	$(PYTHON) benchmarks/environment.py

.PHONY: grafana-rum-test
grafana-rum-test:
	$(PYTHON) tests/integration/grafana_rum.py

.PHONY: rum-replay-test
rum-replay-test:
	$(CARGO) build --locked -p artemis-rum
	$(PYTHON) tests/integration/rum_replay.py
