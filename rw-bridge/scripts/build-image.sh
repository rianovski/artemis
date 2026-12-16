#!/bin/sh
# build-image.sh: builds the static binary, then a FROM scratch image on the
# deploy host (jump2; it cannot reach Docker Hub) and pushes
# registry.example.com/artemis/artemis-rw-bridge:v<Cargo version> with the registry
# config in $REGISTRY_CONFIG. Prints the digest. A release tag is never pushed twice.
set -e
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
tag=v$version
repo=registry.example.com/artemis/artemis-rw-bridge
config=${REGISTRY_CONFIG:-$HOME/Documents/Codex/2026-10-08/bro/work/registry-config.json}
test -r "$config" || { echo "no registry config at $config" >&2; exit 1; }
if command -v cargo-zigbuild >/dev/null 2>&1; then
  cargo zigbuild --release --target x86_64-unknown-linux-musl
else
  CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo build --release --target x86_64-unknown-linux-musl
fi
work=$(mktemp -d)
cp target/x86_64-unknown-linux-musl/release/artemis-rw-bridge "$work/"
cat > "$work/Dockerfile" <<'DOCKERFILE'
FROM scratch
COPY artemis-rw-bridge /artemis-rw-bridge
USER 65532:65532
ENTRYPOINT ["/artemis-rw-bridge"]
DOCKERFILE
(cd "$work" && COPYFILE_DISABLE=1 tar czf "$work.tgz" Dockerfile artemis-rw-bridge)
jump='ssh -o ConnectTimeout=15 -i ~/.ssh/id_ed25519 -W %h:%p -p 80 user@jump.example.com'
scp -q -i ~/.ssh/id_ed25519 -o ProxyCommand="$jump" "$work.tgz" robot@10.0.2.11:/tmp/artemis-rw-bridge-img.tgz
ssh -i ~/.ssh/id_ed25519 -o ProxyCommand="$jump" robot@10.0.2.11 "umask 077; mkdir -p /tmp/rcb && cat > /tmp/rcb/config.json" < "$config"
ssh -i ~/.ssh/id_ed25519 -o ProxyCommand="$jump" robot@10.0.2.11 "set -e; trap 'rm -rf /tmp/rcb' EXIT; if sudo docker --config /tmp/rcb manifest inspect $repo:$tag >/dev/null 2>&1; then echo 'release $tag already exists; bump the version' >&2; exit 1; fi; rm -rf /tmp/arb && mkdir /tmp/arb && tar xzf /tmp/artemis-rw-bridge-img.tgz -C /tmp/arb 2>/dev/null && cd /tmp/arb && sudo docker build -q -t $repo:$tag . >/dev/null && sudo docker --config /tmp/rcb push $repo:$tag 2>&1 | grep digest; rm -rf /tmp/arb /tmp/artemis-rw-bridge-img.tgz"
rm -rf "$work" "$work.tgz"
