#!/bin/sh
# build-image.sh [tag]: builds the agent, then a FROM scratch image on the
# deploy host (jump2; it cannot reach Docker Hub) and pushes it with the
# registry config in $REGISTRY_CONFIG (default: the operator work directory's
# registry-config.json), copied there for the push only. Prints the digest.
# The binary keeps its symbol table so profiles name the agent's own frames;
# debug info is stripped there (zig's linker cannot strip debug info alone).
#
# Versioning: one number for the crate, the image and the chart. With no
# argument the tag is the release v<workspace version> (Cargo.toml), which
# Artemis Insight offers clusters as an update; a release tag is never pushed
# twice, so bump the version first. A test build passes its own tag,
# v<version>-shadow.N, which no cluster is ever offered.
set -e
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
tag=${1:-v$version}
case $tag in
  "v$version"|"v$version"-shadow.*) ;;
  *) echo "the tag $tag does not match the workspace version $version" >&2; exit 1 ;;
esac
repo=registry.example.com/artemis/artemis-sensor
config=${REGISTRY_CONFIG:-$HOME/Documents/Codex/2026-10-08/bro/work/registry-config.json}
test -r "$config" || { echo "no registry config at $config" >&2; exit 1; }
python3 -I scripts/push-host-release.py "$tag" --check-key
ARTEMIS_BUILD="$tag" sh scripts/build.sh -p artemis-sensor
work=$(mktemp -d)
cp target/x86_64-unknown-linux-musl/release/artemis-sensor "$work/"
cat > "$work/Dockerfile" <<'DOCKERFILE'
FROM scratch
COPY artemis-sensor /artemis-sensor
USER 65532:65532
ENTRYPOINT ["/artemis-sensor"]
DOCKERFILE
(cd "$work" && COPYFILE_DISABLE=1 tar czf ../artemis-sensor-img.tgz Dockerfile artemis-sensor)
jump='ssh -o ConnectTimeout=15 -i ~/.ssh/id_ed25519 -W %h:%p -p 80 user@jump.example.com'
scp -q -i ~/.ssh/id_ed25519 -o ProxyCommand="$jump" "$work/../artemis-sensor-img.tgz" robot@10.0.2.11:/tmp/artemis-sensor-img.tgz
ssh -i ~/.ssh/id_ed25519 -o ProxyCommand="$jump" robot@10.0.2.11 "umask 077; mkdir -p /tmp/rc && cat > /tmp/rc/config.json" < "$config"
ssh -i ~/.ssh/id_ed25519 -o ProxyCommand="$jump" robot@10.0.2.11 "set -e; trap 'rm -rf /tmp/rc' EXIT; if [ $tag = v$version ] && sudo docker --config /tmp/rc manifest inspect $repo:$tag >/dev/null 2>&1; then echo 'release $tag already exists; bump the version' >&2; exit 1; fi; rm -rf /tmp/aa && mkdir /tmp/aa && tar xzf /tmp/artemis-sensor-img.tgz -C /tmp/aa 2>/dev/null && cd /tmp/aa && strip --strip-debug artemis-sensor && sudo docker build -q -t $repo:$tag . >/dev/null && sudo docker --config /tmp/rc push $repo:$tag 2>&1 | grep digest; rm -rf /tmp/aa /tmp/artemis-sensor-img.tgz"
rm -rf "$work" "$work/../artemis-sensor-img.tgz"
python3 -I scripts/push-host-release.py "$tag" --sign-image --config "$config"
