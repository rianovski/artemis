# syntax=docker/dockerfile:1
FROM --platform=$BUILDPLATFORM rust:1.99.1-slim-bookworm@sha256:ed2c95ca377d6571b124b05e75e01207973ded639dce7d5542eb7bcd797e32aa AS build
ARG BUILDARCH
ARG TARGETARCH
RUN set -eu; \
    case "$TARGETARCH" in \
        amd64) triple=x86-64-linux-gnu; target=x86_64-unknown-linux-gnu ;; \
        arm64) triple=aarch64-linux-gnu; target=aarch64-unknown-linux-gnu ;; \
        *) echo "Unsupported Linux architecture" >&2; exit 1 ;; \
    esac; \
    apt-get update; \
    if [ "$BUILDARCH" = "$TARGETARCH" ]; then \
        apt-get install -y --no-install-recommends clang libbpf-dev linux-libc-dev; \
    else \
        apt-get install -y --no-install-recommends clang libbpf-dev linux-libc-dev "gcc-$triple" "libc6-dev-$TARGETARCH-cross"; \
    fi; \
    rustup target add "$target"; \
    rm -rf /var/lib/apt/lists/*

WORKDIR /workspace
COPY . .
RUN set -eu; \
    case "$TARGETARCH" in \
        amd64) triple=x86_64-linux-gnu; target=x86_64-unknown-linux-gnu ;; \
        arm64) triple=aarch64-linux-gnu; target=aarch64-unknown-linux-gnu ;; \
        *) exit 1 ;; \
    esac; \
    if [ "$BUILDARCH" != "$TARGETARCH" ]; then \
        case "$TARGETARCH" in \
            amd64) export CC_x86_64_unknown_linux_gnu="$triple-gcc" AR_x86_64_unknown_linux_gnu="$triple-ar" CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER="$triple-gcc" ;; \
            arm64) export CC_aarch64_unknown_linux_gnu="$triple-gcc" AR_aarch64_unknown_linux_gnu="$triple-ar" CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="$triple-gcc" ;; \
        esac; \
    fi; \
    cargo build --release --locked --workspace --target "$target" -j 2; \
    install -d /release/bin /release/lib/artemis /release/licenses; \
    for service in agent gateway metrics traces logs profiles profiler; do \
        install -m 0755 "target/$target/release/artemis-$service" "/release/bin/artemis-$service"; \
    done; \
    clang -target bpfel -O2 -g -Wall -Werror -I"/usr/include/$(gcc -dumpmachine)" \
        -c eBPF/cpu/cpu.bpf.c -o /release/lib/artemis/cpu.bpf.o; \
    clang -target bpfel -O2 -g -Wall -Werror -I"/usr/include/$(gcc -dumpmachine)" \
        -c eBPF/offcpu/offcpu.bpf.c -o /release/lib/artemis/offcpu.bpf.o; \
    clang -target bpfel -O2 -g -Wall -Werror -I"/usr/include/$(gcc -dumpmachine)" \
        -c eBPF/process/process.bpf.c -o /release/lib/artemis/process.bpf.o; \
    clang -target bpfel -O2 -g -Wall -Werror -I"/usr/include/$(gcc -dumpmachine)" \
        -c eBPF/network/tcp.bpf.c -o /release/lib/artemis/tcp.bpf.o; \
    clang -target bpfel -O2 -g -Wall -Werror -I"/usr/include/$(gcc -dumpmachine)" \
        -c eBPF/network/io.bpf.c -o /release/lib/artemis/network-io.bpf.o; \
    clang -target bpfel -mcpu=v3 -O2 -g -Wall -Werror -I"/usr/include/$(gcc -dumpmachine)" \
        -c eBPF/network/dns.bpf.c -o /release/lib/artemis/dns.bpf.o; \
    install -m 0644 LICENSE /release/licenses/ARTEMIS; \
    install -m 0644 eBPF/cpu/LICENSE /release/licenses/ARTEMIS-CPU-BPF; \
    install -m 0644 eBPF/cpu/LICENSE /release/licenses/ARTEMIS-OFFCPU-BPF; \
    install -m 0644 eBPF/cpu/LICENSE /release/licenses/ARTEMIS-PROCESS-BPF; \
    install -m 0644 eBPF/cpu/LICENSE /release/licenses/ARTEMIS-TCP-BPF; \
    install -m 0644 eBPF/cpu/LICENSE /release/licenses/ARTEMIS-NETWORK-IO-BPF; \
    install -m 0644 eBPF/cpu/LICENSE /release/licenses/ARTEMIS-DNS-BPF; \
    printf '%s\n' "$target" > /release/target.txt; \
    rustc -Vv > /release/rustc.txt; \
    cargo -V > /release/cargo.txt; \
    sha256sum Cargo.lock > /release/Cargo.lock.sha256

FROM scratch AS bundle
COPY --from=build /release/ /
