#!/usr/bin/env bash
set -euo pipefail
umask 022

fail() {
    printf '%s\n' "$*" >&2
    exit 1
}

[[ $EUID == 0 ]] || fail "Run this installer as root."
root=/opt/artemis
units=/etc/systemd/system
services=(agent gateway metrics traces logs profiles)
unit="$units/artemis@.service"

case "${1:-}:$#" in
    install:4) release=$2 ;;
    activate:2) release=$2 ;;
    *) fail "Usage: $0 install RELEASE ARCHIVE SHA256 | activate RELEASE" ;;
esac
[[ $release =~ ^[a-zA-Z0-9][a-zA-Z0-9._-]{0,95}$ ]] || fail "Invalid release ID."

install -d -m 0755 "$root" "$root/releases"
install -d -m 0700 /etc/artemis
exec 9>"$root/deploy.lock"
flock -x 9
destination="$root/releases/$release"

if [[ $1 == install ]]; then
    [[ $4 =~ ^[0-9a-f]{64}$ ]] || fail "Expected a lowercase SHA-256 digest."
    [[ ! -e $destination && ! -L $destination ]] || fail "Release already installed."
    case "$(uname -m)" in
        aarch64) expected_target=aarch64-unknown-linux-gnu ;;
        x86_64) expected_target=x86_64-unknown-linux-gnu ;;
        *) fail "Unsupported host architecture." ;;
    esac

    stage=$(mktemp -d "$root/releases/.stage.XXXXXXXX")
    trap 'rm -rf -- "$stage"' EXIT
    install -m 0600 -- "$3" "$stage/release.tar.gz"
    (cd "$stage" && printf '%s  release.tar.gz\n' "$4" | sha256sum --strict --check)
    mkdir -m 0755 "$stage/release"
    tar -xzf "$stage/release.tar.gz" --no-same-owner --no-same-permissions -C "$stage/release"
    (
        cd "$stage/release"
        [[ $(cat target.txt) == "$expected_target" ]] || fail "Release architecture mismatch."
        sha256sum --strict --check SHA256SUMS
        test -f systemd/artemis@.service
        test -f lib/artemis/cpu.bpf.o
        for service in "${services[@]}" profiler; do
            test -x "bin/artemis-$service"
        done
    )
    mv -T -- "$stage/release" "$destination"
    exit 0
fi

[[ -d $destination && ! -L $destination ]] || fail "Install this release before activating it."
for service in "${services[@]}"; do
    state=$(systemctl show -p ActiveState --value "artemis@$service.service")
    case "$state" in
        inactive|failed) ;;
        *) fail "Stop artemis@$service.service before activating another release ($state)." ;;
    esac
done
profile_units=$(systemctl list-units 'artemis-profile-*.socket' 'artemis-profile-*@*.service' \
    'artemis-ebpf-*.socket' 'artemis-ebpf-*@*.service' \
    --state=active,activating,deactivating,reloading,refreshing,maintenance \
    --no-legend --no-pager --plain)
[[ -z $profile_units ]] || fail "Stop Artemis eBPF sockets and captures before activating another release."
if [[ -L $unit || ( -e $unit && ! -f $unit ) ]]; then
    fail "Existing $unit must be a regular file."
fi
if [[ -e $root/current && ! -L $root/current ]]; then
    fail "Existing $root/current must be a release symlink."
fi
stage=$(mktemp -d "$root/.activate.XXXXXXXX")
unit_stage=$(mktemp "$units/.artemis-unit.XXXXXXXX")
trap 'rm -rf -- "$stage"; rm -f -- "$unit_stage"' EXIT
ln -s "releases/$release" "$stage/current"
install -m 0644 "$destination/systemd/artemis@.service" "$unit_stage"
mv -Tf -- "$unit_stage" "$unit"
mv -Tf -- "$stage/current" "$root/current"
systemctl daemon-reload
printf 'Activated %s\n' "$release"
