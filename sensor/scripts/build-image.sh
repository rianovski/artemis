#!/bin/sh
# build-image.sh [tag]: builds the agent and pushes it as a FROM scratch image
# to $REPO, signed (scripts/push-host-release.py has the login). Prints the digest.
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
repo=${REPO:-ghcr.io/rianovski/artemis-sensor}
python3 -I scripts/push-host-release.py "$tag" --check-key
ARTEMIS_BUILD="$tag" sh scripts/build.sh -p artemis-sensor
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp target/x86_64-unknown-linux-musl/release/artemis-sensor "$work/"
# Any strip that knows ELF; without one the image is only larger.
for strip in llvm-strip x86_64-linux-musl-strip x86_64-linux-gnu-strip strip; do
  "$strip" --strip-debug "$work/artemis-sensor" 2>/dev/null && break
done
python3 -I scripts/push-host-release.py "$tag" --image "$work" --entrypoint '["/artemis-sensor"]' --sign-image --repo "$repo"
