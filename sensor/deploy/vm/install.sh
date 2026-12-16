#!/bin/sh
# Installs the Artemis Sensor on a VM or bare-metal host (systemd).
#
#   sudo ./install.sh --cluster NAME --project NAME --env NAME (--token TOKEN | --certs DIR) \
#        [--domain platform.example.com] [--modules security,profiling|none] \
#        [--runtime native|tetragon] [--profiler native|module] \
#        [--metrics-write remote|otlp] \
#        [--log-files "/var/log/{syslog,messages,nginx/*.log}"] [--binary PATH] \
#        [--apm "orders.service=java,billing.service=nodejs"] \
#        [--spans on|off] [--docker-apm on|off]
#
# --apm traces systemd services with OpenTelemetry once the agent runs, each
# UNIT=LANGUAGE (java, nodejs, python, dotnet); each unit restarts once.
#
# --spans (on by default) keeps each request the agent's eBPF probe sees as
# a span: HTTP, PostgreSQL, Redis, Kafka, MySQL, named by Docker container
# (compose service), with no change to the application (agent 0.20.0).
# --docker-apm (on by default where Docker runs) makes the agent's runtime
# Docker's default: a container whose tracing the host group turns on gets the
# OpenTelemetry tracer when Docker next creates it. Docker reloads, no
# container restarts; --uninstall makes runc the default again.
#
# --token is a host-group token from Manage Observability › Hosts: the agent
# makes its key here and gets its certificate for the group (phase 18.1); one
# token enrolls every host of the group until it expires. --certs instead
# holds collector.crt, collector.key and trust-bundle.crt made by hand.
# Once enrolled the agent follows Artemis Insight: pause, remove, update
# itself (the binary lives in /var/lib/artemis-sensor/bin) and renew. The security module's process events come from the agent's own eBPF
# probe (--runtime native, the default) or from Tetragon (--runtime
# tetragon). The profiling module's CPU profiles come from the agent itself
# (--profiler native, the default), which leaves only interpreters (Python,
# the JVM, Node, ...) to the Alloy profiler, or from Alloy alone (--profiler
# module). Metrics go straight into the hub's Prometheus (--metrics-write
# remote, the default: remote write 2.0) or as OTLP through the hub's
# collector (--metrics-write otlp). The other modules, and Tetragon, need Docker; without it, or with --modules none, the
# agent runs alone. Run it again to upgrade or change settings; remove with
# ./install.sh --uninstall.
set -eu

cluster= project= env= certs= token= domain=platform.example.com
modules=security,profiling runtime=native profiler=native metrics_write=remote binary= uninstall= apm=
log_files='/var/log/{syslog,messages,nginx/*.log}'
spans=on docker_apm=on
here=$(cd "$(dirname "$0")" && pwd)

while [ $# -gt 0 ]; do
  case $1 in
    --cluster) cluster=$2; shift 2 ;;
    --project) project=$2; shift 2 ;;
    --env) env=$2; shift 2 ;;
    --certs) certs=$2; shift 2 ;;
    --token) token=$2; shift 2 ;;
    --domain) domain=$2; shift 2 ;;
    --modules) modules=$2; shift 2 ;;
    --runtime) runtime=$2; shift 2 ;;
    --profiler) profiler=$2; shift 2 ;;
    --metrics-write) metrics_write=$2; shift 2 ;;
    --log-files) log_files=$2; shift 2 ;;
    --binary) binary=$2; shift 2 ;;
    --apm) apm=$2; shift 2 ;;
    --spans) spans=$2; shift 2 ;;
    --docker-apm) docker_apm=$2; shift 2 ;;
    --uninstall) uninstall=1; shift ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done
[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 1; }

if [ -n "$uninstall" ]; then
  # runc again for new containers; the runtime stays defined (and runs runc
  # alone) for the containers made with it.
  [ -x /var/lib/artemis-sensor/bin/artemis-sensor ] &&
    /var/lib/artemis-sensor/bin/artemis-sensor docker-runtime remove 2>/dev/null || true
  systemctl disable --now artemis-sensor.service 2>/dev/null || true
  systemctl disable --now artemis-modules.service 2>/dev/null || true
  rm -f /etc/systemd/system/artemis-sensor.service /etc/systemd/system/artemis-modules.service \
    /usr/local/bin/artemis-sensor
  rm -rf /var/lib/artemis-sensor/bin
  if command -v semanage >/dev/null 2>&1; then
    semanage fcontext -d '/var/lib/artemis-sensor/bin(/.*)?' 2>/dev/null || true
  fi
  rm -rf /etc/systemd/system/artemis-sensor.service.d
  systemctl daemon-reload
  echo "removed; /etc/artemis-sensor and /var/lib/artemis-sensor are kept"
  exit 0
fi

[ -n "$cluster" ] && [ -n "$project" ] && [ -n "$env" ] || {
  echo "--cluster, --project and --env are required" >&2; exit 2; }
if [ -z "$token" ] && [ -z "$certs" ] && [ ! -f /etc/artemis-sensor/certs/collector.key ]; then
  echo "--token (from Manage Observability › Hosts) or --certs is required" >&2; exit 2
fi
if [ -n "$certs" ]; then
  for f in collector.crt collector.key trust-bundle.crt; do
    [ -f "$certs/$f" ] || { echo "missing $certs/$f" >&2; exit 1; }
  done
fi
case $runtime in native|tetragon) ;; *) echo "--runtime is native or tetragon" >&2; exit 2 ;; esac
case $profiler in native|module) ;; *) echo "--profiler is native or module" >&2; exit 2 ;; esac
case $metrics_write in remote|otlp) ;; *) echo "--metrics-write is remote or otlp" >&2; exit 2 ;; esac
case $spans in on|off) ;; *) echo "--spans is on or off" >&2; exit 2 ;; esac
case $docker_apm in on|off) ;; *) echo "--docker-apm is on or off" >&2; exit 2 ;; esac
[ -n "$binary" ] || binary=$here/artemis-sensor
[ -x "$binary" ] || { echo "no agent binary at $binary" >&2; exit 1; }

umask 077
mkdir -p /etc/artemis-sensor/certs /var/lib/artemis-sensor/tetragon /var/lib/artemis-sensor/bin
if [ -n "$certs" ]; then
  for f in collector.crt collector.key trust-bundle.crt; do
    [ "$certs/$f" -ef "/etc/artemis-sensor/certs/$f" ] || install -m 600 "$certs/$f" /etc/artemis-sensor/certs/
  done
fi
install -m 755 "$binary" /var/lib/artemis-sensor/bin/artemis-sensor.new
mv /var/lib/artemis-sensor/bin/artemis-sensor.new /var/lib/artemis-sensor/bin/artemis-sensor
ln -sf /var/lib/artemis-sensor/bin/artemis-sensor /usr/local/bin/artemis-sensor
# SELinux enforcing (RHEL, Alma, Rocky): systemd does not execute var_lib_t
# files (status=203/EXEC). The bin directory is labelled bin_t; a self-update
# writes artemis-sensor.new in it, so the new binary gets the same label.
if command -v selinuxenabled >/dev/null 2>&1 && selinuxenabled; then
  if command -v semanage >/dev/null 2>&1; then
    semanage fcontext -a -t bin_t '/var/lib/artemis-sensor/bin(/.*)?' 2>/dev/null ||
      semanage fcontext -m -t bin_t '/var/lib/artemis-sensor/bin(/.*)?'
    restorecon -R /var/lib/artemis-sensor/bin
  else
    # Without policycoreutils-python-utils: a label a full relabel would undo.
    echo "semanage not found: labelling with chcon (install policycoreutils-python-utils to keep it)" >&2
    chcon -R -t bin_t /var/lib/artemis-sensor/bin
  fi
fi
# A new install of a host removed in Artemis Insight runs again.
rm -f /var/lib/artemis-sensor/removed /var/lib/artemis-sensor/update.json
if [ -n "$token" ]; then
  ARTEMIS_PLATFORM=vm ARTEMIS_CLUSTER=$cluster ARTEMIS_CERTS=/etc/artemis-sensor/certs \
    ARTEMIS_ENROLL_URL=https://$domain ARTEMIS_ENROLL_TOKEN=$token \
    /var/lib/artemis-sensor/bin/artemis-sensor enroll || exit 1
fi

use_modules=
if [ "$modules" != none ] && command -v docker >/dev/null 2>&1 && docker compose version >/dev/null 2>&1; then
  use_modules=1
elif [ "$modules" != none ]; then
  echo "Docker Compose not found: installing the agent without its modules" >&2
fi
native=
case ,$modules, in *,security,*) [ "$runtime" = tetragon ] || native=1 ;; esac
cpu=
case ,$modules, in *,profiling,*) [ "$profiler" = module ] || cpu=1 ;; esac
agent_modules=
if [ -n "$use_modules" ]; then
  [ -n "$native" ] || case ,$modules, in *,security,*) agent_modules=security=127.0.0.1:2112 ;; esac
  case ,$modules, in *,profiling,*) agent_modules=${agent_modules:+$agent_modules,}profiling=127.0.0.1:12347 ;; esac
fi

cat > /etc/artemis-sensor/agent.env <<ENV
ARTEMIS_PLATFORM=vm
ARTEMIS_CLUSTER=$cluster
ARTEMIS_PROJECT=$project
ARTEMIS_ENV=$env
ARTEMIS_ENDPOINT=https://$domain/agent/otlp
ARTEMIS_LOGS_ENDPOINT=https://$domain/agent/logs/otlp
ARTEMIS_PROFILES_ENDPOINT=https://$domain/agent/profiles
ARTEMIS_CERTS=/etc/artemis-sensor/certs
ARTEMIS_ENROLL_URL=https://$domain
ARTEMIS_STATE_DIR=/var/lib/artemis-sensor
ARTEMIS_LOG_FILES=$log_files
ARTEMIS_MODULES=$agent_modules
ENV
case ,$agent_modules, in
  *,security=*) echo ARTEMIS_RUNTIME_EVENTS=/var/lib/artemis-sensor/tetragon/tetragon.log >> /etc/artemis-sensor/agent.env ;;
esac
[ -z "$native" ] || echo ARTEMIS_RUNTIME=native >> /etc/artemis-sensor/agent.env
[ "$metrics_write" = otlp ] || echo ARTEMIS_METRICS_WRITE=remote >> /etc/artemis-sensor/agent.env
if [ "$spans" = on ]; then
  echo ARTEMIS_FLOWS=on >> /etc/artemis-sensor/agent.env
  echo ARTEMIS_SPANS=on >> /etc/artemis-sensor/agent.env
fi
if [ -n "$cpu" ]; then
  # The Alloy profiler keeps these executables (the agent's INTERPRETERS).
  cat >> /etc/artemis-sensor/agent.env <<'ENV'
ARTEMIS_PROFILER=native
ARTEMIS_PROFILER_TARGETS=.*/(python[^/]*|pybin|java|node|beam\.smp|ruby[^/]*|php[^/]*|perl|dotnet)
ENV
fi
chmod 600 /etc/artemis-sensor/agent.env

install -m 644 "$here/artemis-sensor.service" /etc/systemd/system/artemis-sensor.service
rm -rf /etc/systemd/system/artemis-sensor.service.d
if [ -n "$native" ]; then
  # The process probe: loading eBPF and reading the tracepoints' formats.
  mkdir -p /etc/systemd/system/artemis-sensor.service.d
  cat > /etc/systemd/system/artemis-sensor.service.d/runtime.conf <<'UNIT'
[Service]
CapabilityBoundingSet=CAP_BPF CAP_PERFMON CAP_SYS_ADMIN CAP_SYS_RESOURCE
UNIT
  chmod 644 /etc/systemd/system/artemis-sensor.service.d/runtime.conf
fi
if [ -n "$cpu" ]; then
  # The CPU profiler: perf events on every CPU (PERFMON), kernel symbol
  # addresses (SYSLOG), mapped files by /proc/<pid>/map_files (SYS_ADMIN).
  # Its memory is mostly the profiled binaries' pages, which the kernel can
  # drop; the Alloy profiler it relieves held ~400 MiB.
  mkdir -p /etc/systemd/system/artemis-sensor.service.d
  cat > /etc/systemd/system/artemis-sensor.service.d/profiler.conf <<'UNIT'
[Service]
CapabilityBoundingSet=CAP_PERFMON CAP_SYSLOG CAP_SYS_ADMIN
MemoryHigh=192M
MemoryMax=256M
UNIT
  chmod 644 /etc/systemd/system/artemis-sensor.service.d/profiler.conf
fi
if [ "$spans" = on ]; then
  # The socket and protocol probes (eBPF) and the flow table: jump2 ran
  # flows at 115-127 MiB.
  mkdir -p /etc/systemd/system/artemis-sensor.service.d
  cat > /etc/systemd/system/artemis-sensor.service.d/spans.conf <<'UNIT'
[Service]
CapabilityBoundingSet=CAP_BPF CAP_PERFMON CAP_SYS_ADMIN CAP_SYS_RESOURCE
MemoryHigh=192M
MemoryMax=256M
UNIT
  chmod 644 /etc/systemd/system/artemis-sensor.service.d/spans.conf
fi
# APM tracers (systemd services, containers) are pulled here by the agent.
# Readable by every user: an application in a container may run as any.
mkdir -p /opt/artemis/apm
chmod 755 /opt/artemis /opt/artemis/apm
if [ "$docker_apm" = on ] && command -v docker >/dev/null 2>&1; then
  runc=$(command -v runc || echo /usr/bin/runc)
  mkdir -p /usr/local/libexec
  cat > /usr/local/libexec/artemis-runc <<SHIM
#!/bin/sh
# Docker's runtime from the Artemis Sensor (container APM): the agent adds the
# tracer to a container its host group traces, then runs runc. Without the
# agent, runc alone.
agent=/var/lib/artemis-sensor/bin/artemis-sensor
[ -x "\$agent" ] && ARTEMIS_RUNC=$runc exec "\$agent" oci-runtime "\$@"
exec $runc "\$@"
SHIM
  chmod 755 /usr/local/libexec/artemis-runc
  command -v restorecon >/dev/null 2>&1 && restorecon /usr/local/libexec/artemis-runc
  /var/lib/artemis-sensor/bin/artemis-sensor docker-runtime install ||
    echo "container APM is off: Docker's runtime was left as it was" >&2
fi
services=
[ -n "$native" ] || case ,$modules, in *,security,*) services=tetragon ;; esac
case ,$modules, in *,profiling,*) services="$services profiler" ;; esac
# No container to run (security on the native probe only): an empty list
# would make compose start every service.
if [ -z "$(echo $services)" ]; then
  use_modules=
  systemctl disable --now artemis-modules.service 2>/dev/null || true
  rm -f /etc/systemd/system/artemis-modules.service
fi
if [ -n "$use_modules" ]; then
  mkdir -p /opt/artemis-sensor/modules/tetragon
  install -m 644 "$here/modules.compose.yaml" "$here/profiler.alloy" /opt/artemis-sensor/modules/
  cp "$here"/tetragon/* /opt/artemis-sensor/modules/tetragon/
  sed "s#up -d --remove-orphans#up -d --remove-orphans $services#" "$here/artemis-modules.service" \
    > /etc/systemd/system/artemis-modules.service
  chmod 644 /etc/systemd/system/artemis-modules.service
fi
systemctl daemon-reload
if [ -n "$use_modules" ]; then
  # Restarted so a changed module list (Tetragon off for --runtime native) applies.
  # A module that cannot start (image pull, Docker) is reported; the agent
  # itself is still installed.
  systemctl enable artemis-modules.service
  systemctl restart artemis-modules.service || {
    echo "artemis-modules did not start; the agent runs without it. Fix and run: systemctl restart artemis-modules" >&2
    journalctl -u artemis-modules.service -n 10 --no-pager >&2 || true; }
fi
systemctl enable artemis-sensor.service
systemctl restart artemis-sensor.service
sleep 3
systemctl is-active --quiet artemis-sensor.service || {
  journalctl -u artemis-sensor.service -n 20 --no-pager >&2; exit 1; }
echo "artemis-sensor $(/var/lib/artemis-sensor/bin/artemis-sensor version | cut -d' ' -f2) running as $cluster on $(hostname)"

# A unit that cannot be traced is reported; the agent stays installed.
for pair in $(echo "$apm" | tr ',' ' '); do
  unit=${pair%%=*} lang=${pair#*=}
  [ "$unit" != "$pair" ] && [ -n "$lang" ] || { echo "APM: $pair is not UNIT=LANGUAGE" >&2; continue; }
  /var/lib/artemis-sensor/bin/artemis-sensor host-apm enable --unit "$unit" --lang "$lang" --restart ||
    echo "APM: $unit was not traced (see above)" >&2
done
