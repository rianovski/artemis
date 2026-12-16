#!/bin/sh
# The VM package: the static agent binary, the systemd units, the install
# script and the modules' configuration, as one tarball.
#   scripts/package-vm.sh VERSION   ->  target/artemis-sensor-vm-VERSION.tar.gz
set -eu
version=${1:?version}
cd "$(dirname "$0")/.."
sh scripts/build.sh -q -p artemis-sensor
out=target/package/artemis-sensor-vm-$version
rm -rf "$out" && mkdir -p "$out"
cp -R deploy/vm/. "$out/"
cp target/x86_64-unknown-linux-musl/release/artemis-sensor "$out/artemis-sensor"
# No macOS resource forks (._*) in the archive.
COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -C target/package -czf "target/artemis-sensor-vm-$version.tar.gz" "artemis-sensor-vm-$version"
shasum -a 256 "target/artemis-sensor-vm-$version.tar.gz"
