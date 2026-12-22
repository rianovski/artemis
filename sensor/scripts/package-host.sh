#!/bin/sh
# Host packages (phase 18): the Linux VM package and the Windows package, both
# from this tree, pushed as one release to registry.example.com/artemis/artemis-sensor-host
# (scripts/push-host-release.py). Enrolled hosts update themselves to it.
#   scripts/package-host.sh [TAG] [--dry-run]   (TAG defaults to v<workspace version>)
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
tag=${1:-v$version}
case $tag in
  "v$version"|"v$version"-shadow.*) ;;
  *) echo "the tag $tag does not match the workspace version $version" >&2; exit 1 ;;
esac
python3 -I scripts/push-host-release.py "$tag" --check-key
sh scripts/build.sh -q -p artemis-sensor
cargo zigbuild -q --release --target x86_64-pc-windows-gnu -p artemis-sensor
out=target/package/host-$tag
rm -rf "$out" && mkdir -p "$out/linux" "$out/windows"
cp -R deploy/vm/. "$out/linux/"
cp target/x86_64-unknown-linux-musl/release/artemis-sensor "$out/linux/artemis-sensor"
cp deploy/windows/install.ps1 "$out/windows/"
cp target/x86_64-pc-windows-gnu/release/artemis-sensor.exe "$out/windows/"
if [ "${2:-}" = --dry-run ]; then
  ls -la "$out/linux" "$out/windows"
  exit 0
fi
python3 -I scripts/push-host-release.py "$tag" "$out/linux" "$out/windows" --out target
