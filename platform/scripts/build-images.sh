#!/bin/sh
# build-images.sh: builds the four stores as static musl binaries, then one
# FROM scratch image per store:
#
#   ghcr.io/rianovski/artemis-<store>:v<workspace version>
#
# They are pushed without Docker by sensor/scripts/push-host-release.py, which
# also describes the registry login. A release tag is never pushed twice: bump
# the workspace version first. Prints one digest per image.
#
#   sh scripts/build-images.sh            build, push all four
#   sh scripts/build-images.sh --local    build the images in local Docker only
#   STORES="metrics logs" sh scripts/build-images.sh
set -e
cd "$(dirname "$0")/.."
version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
tag=v$version
registry=${REGISTRY:-ghcr.io/rianovski}
stores=${STORES:-metrics logs traces profiles}
target=x86_64-unknown-linux-musl

packages=""
for store in $stores; do packages="$packages -p artemis-$store"; done
# shellcheck disable=SC2086
if command -v cargo-zigbuild >/dev/null 2>&1; then
  cargo zigbuild --release --locked --target $target $packages
else
  CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo build --release --locked --target $target $packages
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
for store in $stores; do
  mkdir "$work/$store"
  cp "target/$target/release/artemis-$store" "$work/$store/"
  cp "configs/$store.example.toml" "$work/$store/config.example.toml"
  cat > "$work/$store/Dockerfile" <<DOCKERFILE
FROM scratch
COPY artemis-$store /usr/local/bin/artemis-$store
COPY config.example.toml /etc/artemis/$store.example.toml
USER 65532:65532
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/artemis-$store"]
CMD ["--config", "/etc/artemis/$store.toml"]
DOCKERFILE
done

if [ "${1:-}" = "--local" ]; then
  for store in $stores; do
    docker build -q --platform linux/amd64 -t "$registry/artemis-$store:$tag" "$work/$store"
  done
  exit 0
fi

for store in $stores; do
  root="$work/$store/root"
  mkdir -p "$root/usr/local/bin" "$root/etc/artemis"
  cp "$work/$store/artemis-$store" "$root/usr/local/bin/"
  cp "$work/$store/config.example.toml" "$root/etc/artemis/$store.example.toml"
  python3 -I ../sensor/scripts/push-host-release.py "$tag" --image "$root" --repo "$registry/artemis-$store" \
    --entrypoint "[\"/usr/local/bin/artemis-$store\"]" --cmd "[\"--config\", \"/etc/artemis/$store.toml\"]"
done
