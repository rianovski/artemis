#!/usr/bin/env bash
set -euo pipefail

fail() {
    printf '%s\n' "$*" >&2
    exit 1
}

unit=${ARTEMIS_PROFILE_UNIT:-}
[[ $unit =~ ^[a-zA-Z0-9][a-zA-Z0-9._@-]*\.service$ ]] || fail "Set ARTEMIS_PROFILE_UNIT to an exact service unit."
case "${1:-}" in
    cpu) object=cpu; options=(--pprof) ;;
    off_cpu) object=offcpu; options=(--pprof --off-cpu) ;;
    process) object=process; options=(--process-events --process-cgroup) ;;
    tcp_connect) object=tcp; options=(--tcp-connect --tcp-cgroup) ;;
    network_io) object=network-io; options=(--network-io --network-cgroup) ;;
    dns) object=dns; options=(--dns --dns-cgroup) ;;
    *) fail "Unknown capture mode." ;;
esac

properties=$(systemctl show --property=MainPID --property=ControlGroup -- "$unit")
pid= cgroup=
while IFS='=' read -r key value; do
    case "$key" in
        MainPID) pid=$value ;;
        ControlGroup) cgroup=$value ;;
    esac
done <<< "$properties"
[[ $pid =~ ^[1-9][0-9]*$ && $cgroup == /* && $cgroup != / ]] ||
    fail "Profile target must have a running main process and a cgroup."
IFS= read -r stat < "/proc/$pid/stat" || fail "Could not read profile target identity."
read -r -a fields <<< "${stat##*) }"
ticks=${fields[19]:-}
[[ $ticks =~ ^[0-9]+$ ]] || fail "Could not read profile target start ticks."

exec /opt/artemis/current/bin/artemis-profiler --pid "$pid" --expect-start-ticks "$ticks" \
    --expect-cgroup "$cgroup" --object "/opt/artemis/current/lib/artemis/$object.bpf.o" \
    --duration 5 --socket-activated "${options[@]}"
