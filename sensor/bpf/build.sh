#!/bin/sh
# Rebuilds bpf/flows.bpf.o, bpf/process.bpf.o and bpf/wakeup.bpf.o, which the agent embeds. Needs a clang with the
# BPF target (Homebrew llvm on macOS; Apple's clang has none).
# -mcpu=v2: classic XADD atomics. Newer clang emits fetch atomics for v3,
# which Ubuntu 20.04's 5.4 rejects (RHEL 8's 4.18 has them backported).
set -e
cd "$(dirname "$0")"
CLANG=${CLANG:-$(ls /opt/homebrew/Cellar/llvm*/*/bin/clang 2>/dev/null | head -1)}
${CLANG:-clang} -target bpf -mcpu=v2 -O2 -g -c flows.bpf.c -o flows.bpf.o
${CLANG:-clang} -target bpf -mcpu=v2 -O2 -g -DARTEMIS_HTTP_OFF -c flows.bpf.c -o flows_base.bpf.o
${CLANG:-clang} -target bpf -mcpu=v2 -O2 -g -c process.bpf.c -o process.bpf.o
${CLANG:-clang} -target bpf -mcpu=v2 -O2 -g -c wakeup.bpf.c -o wakeup.bpf.o
echo "built $(pwd)/flows.bpf.o $(pwd)/process.bpf.o $(pwd)/wakeup.bpf.o"
