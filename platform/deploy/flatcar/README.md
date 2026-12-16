# Artemis on Flatcar

Use the native systemd profile or the Docker profile on a dedicated host.
Both examples keep service and admin endpoints on loopback and use the same
ports. The backends require separate random credentials with explicit tenant
and read/write permissions. The shipped configs are templates with placeholder
verifiers. Provision real credentials before accepting traffic.

## Build a Linux release

Run Docker Engine with Buildx and Python 3.11 or newer on the build host. Choose
`amd64` for x86-64 or `arm64` for AArch64.

```bash
arch=arm64
output="$PWD/artifacts/linux-release"
mkdir -p "$output"
docker buildx build --platform "linux/$arch" --target bundle \
  -f deploy/docker/linux-release.Dockerfile \
  --output "type=local,dest=$output/$arch" .
python3 deploy/flatcar/package.py "$output/$arch" "$output/artemis-linux-$arch.tar.gz" \
  > "$output/artemis-linux-$arch.sha256"
```

The archive contains seven binaries, six BPF objects, the systemd profiles,
config templates, licenses and hashes. Publish the archive SHA-256 over a trusted
release channel and transfer the installer from the same reviewed checkout.

## Native systemd installation

Flatcar keeps `/usr` read-only. The installer stages versioned bundles below
`/opt/artemis/releases` and links the active one through `/opt/artemis/current`.
Set `release`, `archive` and `digest` to the chosen release ID, archive path and
trusted SHA-256. Run the following on the guest.

```bash
sudo install -d -m 0755 /opt/artemis
sudo install -m 0755 install-release.sh /opt/artemis/install-release
sudo /opt/artemis/install-release install "$release" "$archive" "$digest"
sudo /opt/artemis/install-release activate "$release"
services=(agent gateway metrics traces logs profiles)
units=()
for service in "${services[@]}"; do
    sudo install -m 0600 "/opt/artemis/current/configs/$service.toml" "/etc/artemis/$service.toml"
    units+=("artemis@$service.service")
done
# Edit the installed config files and supply credentials before enabling services.
sudo systemctl enable --now "${units[@]}"
```

Systemd loads root-owned TOML as a credential. Use root-owned files with mode
0600 at `/etc/artemis/<service>.env` for referenced environment tokens. Backends
use private state directories with `data` relative to their service working
directory. Keep the tenant IDs in the configuration when opening existing
journals. Plan a storage migration before retiring a tenant from durable state.

For gateway TLS, install `gateway-tls.conf` from the release's `systemd` directory
as `/etc/systemd/system/artemis@gateway.service.d/tls.conf`. Place the certificate
chain and key in `/etc/artemis/gateway.tls.crt` and `/etc/artemis/gateway.tls.key`,
and set `[tls]` paths to `/run/credentials/artemis@gateway.service/tls.crt` and
`/run/credentials/artemis@gateway.service/tls.key`. For a private CA, install
`agent-tls.conf` as `/etc/systemd/system/artemis@agent.service.d/tls.conf`,
place the CA bundle at `/etc/artemis/agent.ca.crt` and set
`exporter_ca_file = "/run/credentials/artemis@agent.service/ca.crt"` under
`[metrics]`. Use an HTTPS exporter hostname present in the certificate and
configure `exporter_token_env`. Run `systemctl daemon-reload` and restart the
affected units after changing drop-ins, certificates or configs.

For journald collection, configure an exact service in `[[logs.journal]]` and
install `agent-journal.conf` as
`/etc/systemd/system/artemis@agent.service.d/journal.conf`. The supplementary
group grants the agent read access to the system journal. Enable it only for an
agent that may read those logs. Reload systemd and restart the instance. The
agent follows the configured unit through Flatcar's `/usr/bin/journalctl`.

### Periodic eBPF profiles

The optional profile socket starts a collector for one configured systemd
service. The agent connects using a supplementary group and keeps its empty
capability set. The collector bootstraps with BPF, PERFMON, SETUID and SETGID,
then drops privileges after attaching. Each connection resolves the target's
current main PID and verifies its start time and cgroup v2 path before capture.

The target must allow the collector to read its proc namespace entry. For an
application with a static nonroot user and no capabilities, set the helper's
`User=` to the application's user in a service drop-in. Reset
`CapabilityBoundingSet=`, then set `CapabilityBoundingSet=CAP_BPF CAP_PERFMON`
and `AmbientCapabilities=CAP_BPF CAP_PERFMON`. The collector clears both
capabilities after attach. Targets with restricted proc access or extra
capabilities need an explicit host access policy.

Set `target_unit` to the service to profile. Install the profile socket and
collector unit from the active release.

~~~sh
sudo groupadd --system artemis-profile
systemd=/opt/artemis/current/systemd
sudo install -m 0644 "$systemd/artemis-profile-cpu.socket" /etc/systemd/system/
sudo install -m 0644 "$systemd/artemis-profile-cpu@.service" /etc/systemd/system/
sudo install -D -m 0644 "$systemd/agent-profiler.conf" \
  /etc/systemd/system/artemis@agent.service.d/profiler.conf
printf 'ARTEMIS_PROFILE_UNIT=%s\n' "$target_unit" |
  sudo install -m 0600 /dev/stdin /etc/artemis/profile-cpu.env
sudo systemctl daemon-reload
sudo systemctl enable --now artemis-profile-cpu.socket
~~~

Merge `[profiles]` and its target into `/etc/artemis/agent.toml` from the
release's `configs/agent.profiles.toml`. Set `ARTEMIS_PROFILE_WRITER` in
`/etc/artemis/agent.env` to the profile backend's write credential. Enable
`artemis@profiles.service`, or point the exporter at a trusted HTTPS endpoint.
Restart the agent to read the config and supplementary group. Check
`/profiles/metrics` for captures, export acknowledgements and failures.

For a second target or off-CPU capture, copy the socket and service template
under a matching `artemis-profile-<target>` name. Assign a separate
`ListenStream` path and `EnvironmentFile`. Change the wrapper's `cpu` argument
to `off_cpu` for an off-CPU target and set the matching `kind` in the agent.
Keep socket group access restricted to the agent. Stop the agent, its profile
sockets and any active capture instances before changing releases.

### eBPF event sockets

The release package includes socket and service units for `process`,
`tcp_connect`, `network_io` and `dns`. Install only the modes you want.
The wrapper resolves the configured systemd service and uses cgroup v2
scope for event captures. The kernel and proc access requirements above
also apply. DNS uses UDP port 53 in the packaged wrapper.

```sh
mode=network_io
target_unit=checkout.service
systemd=/opt/artemis/current/systemd
sudo install -m 0644 "$systemd/artemis-ebpf-$mode.socket" /etc/systemd/system/
sudo install -m 0644 "$systemd/artemis-ebpf-$mode@.service" /etc/systemd/system/
sudo install -D -m 0644 "$systemd/agent-profiler.conf" \
  /etc/systemd/system/artemis@agent.service.d/profiler.conf
printf 'ARTEMIS_PROFILE_UNIT=%s\n' "$target_unit" |
  sudo install -m 0600 /dev/stdin "/etc/artemis/ebpf-$mode.env"
sudo systemctl daemon-reload
sudo systemctl enable --now "artemis-ebpf-$mode.socket"
```

Use the same `kind` in the [agent log configuration](../../OPERATIONS.md#ebpf-event-logs)
and restart the agent. The sockets are group-owned by `artemis-profile`.
Create that system group before starting the units. Stop enabled event sockets
and active captures before switching releases.

The defaults are one CPU, 512 MiB RAM, 64 tasks, 8,192 file descriptors and 30
seconds to stop per service. Use per-instance systemd drop-ins to set host
budgets. Keep application drain deadlines below the unit stop timeout. Check
`/readyz` on loopback ports 8080, 8081, 9010, 9012, 9014 and 9016. Inspect
`journalctl -u artemis@metrics.service` for the metrics service, or substitute
the affected instance.

The CPU profiler is run separately against a selected process. Start with
`/opt/artemis/current/bin/artemis-profiler --check-kernel` and pass
`--object /opt/artemis/current/lib/artemis/cpu.bpf.o` for capture. See
[kernel and permission requirements](../../docs/ebpf-kernel-compatibility.md).
For blocked off-CPU intervals, add `--off-cpu` and pass
`--object /opt/artemis/current/lib/artemis/offcpu.bpf.o`.
For fork, exec and exit events, add `--process-events` and pass
`--object /opt/artemis/current/lib/artemis/process.bpf.o`. Add `--process-cgroup`
to include the selected PID's exact cgroup v2 membership within its PID namespace.
For outbound TCP attempts, add `--tcp-connect` and pass
`--object /opt/artemis/current/lib/artemis/tcp.bpf.o`. Use `--tcp-cgroup`
for the equivalent cgroup scope.
For TCP and UDP socket byte totals, add `--network-io` and pass
`--object /opt/artemis/current/lib/artemis/network-io.bpf.o`.
For UDP DNS correlation, add `--dns` and pass
`--object /opt/artemis/current/lib/artemis/dns.bpf.o`.

## Upgrade and rollback

Stage the new release with `install` while the old services are running.
Record the active release with `readlink /opt/artemis/current`, stop the six
instances, and back up their configs and all four private state directories.
The durable data paths are `/var/lib/private/artemis-<service>/data` when
using the shipped templates. Back up and restore the full journal using a trusted
Python 3 environment with access to the offline data. See the
[journal backup procedure](../../OPERATIONS.md#offline-journal-backup-and-restore).

Run `sudo /opt/artemis/install-release activate "$release"` and start the same
instances. Check readiness and query known records for every configured backend.
To roll back a storage-compatible release, stop the instances, activate the
previous release ID, start the instances and recheck the same records. For a
storage format change, restore the matching offline backup and configs before
starting the older release. The installer keeps release IDs immutable and
rejects activation while an Artemis native instance is active. It replaces the
systemd template at its stable path on activation. Put local overrides in
instance drop-ins.

## Docker systemd profile

Flatcar's Docker Engine can run the systemd-managed container profile without a
Compose plugin. Install `artemis-container@.service` in
`/etc/systemd/system`. Build the images with the repository's
[runtime image definitions](../docker/phase8-bake.hcl) on the build host.
Import or pull the intended platform's images before starting services.
Use a verified local image ID or a staged registry digest in each
`/etc/artemis-container/<service>.image` file as `ARTEMIS_IMAGE=<reference>`.

For each service, put its TOML in
`/etc/artemis-container/<service>/<service>.toml` and any certificates it needs
in the same service directory. The directory and its files are mounted
read-only as `/etc/artemis` in the container. Set the directory to root:65532
mode 0750 and the files to root:65532 mode 0640. Create a root-owned mode 0600
`/etc/artemis-container/<service>.env` for Docker environment tokens. Use an
empty file when no token is needed. Create `/var/lib/artemis-container/<service>`
owned by 65532:65532 with mode 0700 and keep `data_dir = "data"` in backend TOML.

Stop the native instances before switching profiles. Reload systemd and enable
the same instance names under `artemis-container@<service>.service`.
The profile uses host networking so the loopback configs work unchanged. It
shares the host's network boundary and requires a trusted host. Container
processes run with UID/GID 65532, a read-only root filesystem, no capabilities,
and Docker CPU, memory and PID limits. Their state lives in separate directories
from the native profile. Use offline backup and restore for migration between
profiles. For network policy isolation, use the
[Kubernetes profile](../kubernetes/README.md).

## Optional Hyper-V deployment check

Provision a disposable AMD64 Flatcar guest on a Windows Hyper-V host using a
verified Flatcar VHDX and SSH public-key provisioning. The upstream guide
documents the Generation 2 firmware settings and config-drive flow. Use a
private lab switch and a fresh key. Record the Windows and Hyper-V versions,
Flatcar image digest, `/etc/os-release`, `uname -m` and
`systemd-detect-virt` from the guest. See the [Flatcar Hyper-V guide](https://www.flatcar.org/docs/latest/deploy/virt-options/hyper-v/).

Install the AMD64 archive and repeat native readiness, the resource checks and
the Docker systemd profile checks on that guest. Stage two storage-compatible
release bundles to run the same four-backend upgrade and rollback test from an
SSH-capable build host. Activate the previous release first. The test replaces
backend configs and enables the six native units, so use only a disposable
guest with fresh state and mark it with
`sudo touch /run/artemis-disposable-validation`.

```bash
python3 tests/flatcar/validate_upgrade.py --ssh-config /path/to/ssh_config \
  flatcar-test-host previous-release candidate-release
```

Record the output of the test and the service status after a guest reboot. The
[local validation](../../docs/development/phase-9-progress.md) tracks the
Flatcar QEMU and AMD64 emulation runs separately from Hyper-V.
