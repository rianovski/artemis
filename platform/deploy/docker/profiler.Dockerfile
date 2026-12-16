# syntax=docker/dockerfile:1
FROM rust:1.99.1-slim-bookworm@sha256:ed2c95ca377d6571b124b05e75e01207973ded639dce7d5542eb7bcd797e32aa AS build
RUN apt-get update && apt-get install -y --no-install-recommends clang libbpf-dev linux-libc-dev python3 \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /workspace
COPY . .
RUN clang -target bpf -O2 -g -Wall -Werror -I/usr/include/$(gcc -dumpmachine) -c eBPF/cpu/cpu.bpf.c -o /cpu.bpf.o \
    && clang -target bpf -O2 -g -Wall -Werror -I/usr/include/$(gcc -dumpmachine) -c eBPF/offcpu/offcpu.bpf.c -o /offcpu.bpf.o \
    && clang -target bpf -O2 -g -Wall -Werror -I/usr/include/$(gcc -dumpmachine) -c eBPF/process/process.bpf.c -o /process.bpf.o \
    && clang -target bpf -O2 -g -Wall -Werror -I/usr/include/$(gcc -dumpmachine) -c eBPF/network/tcp.bpf.c -o /tcp.bpf.o \
    && clang -target bpf -O2 -g -Wall -Werror -I/usr/include/$(gcc -dumpmachine) -c eBPF/network/io.bpf.c -o /network-io.bpf.o \
    && clang -target bpf -mcpu=v3 -O2 -g -Wall -Werror -I/usr/include/$(gcc -dumpmachine) -c eBPF/network/dns.bpf.c -o /dns.bpf.o \
    && cargo build --release --locked -p artemis-profiler

FROM build AS test
RUN clang -O2 -g -Wall -Werror -pthread -fno-omit-frame-pointer -fno-optimize-sibling-calls -no-pie tests/compatibility/profiler_workload.c -o /usr/local/bin/artemis-cpu-fixture \
    && clang -O2 -g -Wall -Werror -pthread -fno-omit-frame-pointer -fno-optimize-sibling-calls -no-pie benchmarks/profiler_workload.c -o /usr/local/bin/artemis-profiler-bench-fixture
USER 65532:65532
CMD ["python3", "tests/compatibility/profiler_e2e.py"]

FROM test AS profile-integration
USER 0:0
RUN clang -O2 -g -Wall -Werror -pthread -fno-omit-frame-pointer -fno-optimize-sibling-calls \
      -fPIE -pie tests/compatibility/profiler_workload.c -o /usr/local/bin/artemis-pie-fixture \
    && clang -O2 -g -Wall -Werror -fno-omit-frame-pointer -fno-optimize-sibling-calls \
      -fPIC -shared tests/compatibility/profiler_shared.c -o /usr/local/lib/libartemis-profile-fixture.so \
    && clang -O2 -g -Wall -Werror -pthread -fno-omit-frame-pointer -fno-optimize-sibling-calls \
      -DARTEMIS_SHARED_FIXTURE -fPIE -pie tests/compatibility/profiler_workload.c \
      -Wl,-rpath,/usr/local/lib -L/usr/local/lib -lartemis-profile-fixture -o /usr/local/bin/artemis-shared-fixture \
    && cargo build --release --locked -p artemis-profiles
CMD ["python3", "tests/integration/profiler_pprof.py"]

FROM profile-integration AS profile-agent-integration
RUN cargo build --release --locked -p artemis-agent
CMD ["python3", "tests/integration/agent_profiles.py"]

FROM profile-agent-integration AS event-agent-integration
RUN cargo build --release --locked -p artemis-logs -p artemis-gateway
CMD ["python3", "tests/integration/agent_ebpf.py"]

FROM debian:bookworm-slim@sha256:99c0b25c46d0214d5a2091092e7908907dcaecd6a962cde0ac700acee222b6f3 AS runtime
COPY --from=build /workspace/target/release/artemis-profiler /usr/local/bin/artemis-profiler
COPY --from=build /cpu.bpf.o /usr/lib/artemis/cpu.bpf.o
COPY --from=build /offcpu.bpf.o /usr/lib/artemis/offcpu.bpf.o
COPY --from=build /process.bpf.o /usr/lib/artemis/process.bpf.o
COPY --from=build /tcp.bpf.o /usr/lib/artemis/tcp.bpf.o
COPY --from=build /network-io.bpf.o /usr/lib/artemis/network-io.bpf.o
COPY --from=build /dns.bpf.o /usr/lib/artemis/dns.bpf.o
COPY eBPF/cpu/LICENSE /usr/share/licenses/artemis-cpu-bpf/LICENSE
COPY eBPF/cpu/LICENSE /usr/share/licenses/artemis-offcpu-bpf/LICENSE
COPY eBPF/cpu/LICENSE /usr/share/licenses/artemis-process-bpf/LICENSE
COPY eBPF/cpu/LICENSE /usr/share/licenses/artemis-tcp-bpf/LICENSE
COPY eBPF/cpu/LICENSE /usr/share/licenses/artemis-network-io-bpf/LICENSE
COPY eBPF/cpu/LICENSE /usr/share/licenses/artemis-dns-bpf/LICENSE
USER 65532:65532
ENTRYPOINT ["artemis-profiler"]
CMD ["--check-kernel"]
