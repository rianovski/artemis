#!/bin/sh
# build-images.sh: builds the four stores as static musl binaries, then one
# FROM scratch image per store, the way the hub's other components
# (artemis-rw-bridge, artemis-sensor) are released:
#
#   registry.example.com/artemis/artemis-<store>:v<workspace version>
#
# Images are built and pushed on the deploy host (jump2, which cannot
# reach Docker Hub) with the registry config in $REGISTRY_CONFIG. A release
# tag is never pushed twice: bump the workspace version first. Prints one
# digest per image.
#
#   sh scripts/build-images.sh            build, push all four
#   sh scripts/build-images.sh --local    build the images in local Docker only
#   STORES="metrics logs" sh scripts/build-images.sh
set -e
cd "$(dirname "$0")/.."
version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
tag=v$version
registry=${REGISTRY:-registry.example.com/artemis}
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
trap 'rm -rf "$work" "$work.tgz"' EXIT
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

config=${REGISTRY_CONFIG:-$HOME/Documents/Codex/2026-10-08/bro/work/registry-config.json}
test -r "$config" || { echo "no registry config at $config" >&2; exit 1; }
(cd "$work" && COPYFILE_DISABLE=1 tar czf "$work.tgz" .)
jump='ssh -o ConnectTimeout=15 -i ~/.ssh/id_ed25519 -W %h:%p -p 80 user@jump.example.com'
host=robot@10.0.2.11
scp -q -i ~/.ssh/id_ed25519 -o ProxyCommand="$jump" "$work.tgz" $host:/tmp/artemis-img.tgz
ssh -i ~/.ssh/id_ed25519 -o ProxyCommand="$jump" $host "umask 077; mkdir -p /tmp/rca && cat > /tmp/rca/config.json" < "$config"
ssh -i ~/.ssh/id_ed25519 -o ProxyCommand="$jump" $host "set -e; trap 'rm -rf /tmp/rca /tmp/artemis-img /tmp/artemis-img.tgz' EXIT
for store in $stores; do
  if sudo docker --config /tmp/rca manifest inspect $registry/artemis-\$store:$tag >/dev/null 2>&1; then
    echo \"release artemis-\$store:$tag already exists; bump the version\" >&2; exit 1
  fi
done
rm -rf /tmp/artemis-img && mkdir /tmp/artemis-img && tar xzf /tmp/artemis-img.tgz -C /tmp/artemis-img 2>/dev/null
for store in $stores; do
  sudo docker build -q -t $registry/artemis-\$store:$tag /tmp/artemis-img/\$store >/dev/null
  printf 'artemis-%s:%s ' \$store $tag
  sudo docker --config /tmp/rca push $registry/artemis-\$store:$tag 2>&1 | grep digest
done"
