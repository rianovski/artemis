# Phase 7: the agent's own eBPF modules (2026-10-27)

Phase 7 replaces Tetragon and the profiler with code in the agent. Beyla is
also in scope, and is kept in Go if it cannot be matched. Pixie stays for TLS.

## 7a: runtime events instead of Tetragon

Today's Tetragon has no TracingPolicy. It reports process exec and exit
only, as the `tetragon_*` series and as the event lines in Loki
(`source="tetragon"`). With `ARTEMIS_RUNTIME=native`, the agent produces both
from its own probe.

`bpf/process.bpf.c` has three hooks, all present from kernel 4.18 to 5.15:

- **Tracepoint `sched/sched_process_exec`:** gives the binary as execve was
  given it, which is Tetragon's `binary`. The offset of the tracepoint's
  `filename` field is read from tracefs at start, because RHEL 9 puts it at
  12 rather than 8.
- **Kprobe `wake_up_new_task`:** fires for new processes only (not threads),
  so a child inherits its parent's binary and pod.
- **Tracepoint `sched/sched_process_exit`:** fires when the thread group
  leader exits.

`crates/agent/src/runtime.rs` keeps the process table (at most 65 536
processes) and applies Tetragon's rules:

| Tetragon (today) | The agent |
|---|---|
| procfs walk at start | `/proc` scan; a process seen before its pod gets the pod when the pod list changes or when it forks |
| `metrics-label-filter`: `namespace,workload` (k8s), `binary` (VM) | the same labels; a ReplicaSet maps to its Deployment, otherwise the owner name |
| `export-denylist`: host, `cilium`, `kube-system` (k8s) | the same |
| `health_check` export filter | an exec probe's process (binary and arguments match the pod's liveness, readiness or startup command) and its children are counted but not exported |
| `export-rate-limit` 1000/min | a token bucket of 1000/min, counted in `tetragon_export_ratelimit_events_dropped_total` |
| `tetragon_events_total`, `_errors_total`, `_observer_ringbuf_events_{received,lost}_total`, `_process_cache_size` | the same names, `component="tetragon"` |

### Verification

Shadows ran beside today's Tetragon on the same nodes:
`artemis-sensor-next` on `node-drsmoke01` (cluster `lab-k3s-next`,
`deploy/shadow-runtime.yaml`) and a transient unit on jump2
(`lab-vm-next`). The comparison script counted increases over 10
minutes.

| | Tetragon | Agent |
|---|---|---|
| k3s PROCESS_EXEC | 8871 | 8847 (0.997) |
| k3s PROCESS_EXIT | 13041 | 13014 (0.998) |
| VM PROCESS_EXEC | 10688 | 10556 (0.988) |
| VM PROCESS_EXIT | 17393 | 17249 (0.992) |
| VM exported lines | 9978 | 10022 |
| VM rate-limit drops | 18454 | 18531 |
| events lost | 0 | 0 |

Per-workload and per-binary counts match row for row. On demo-postgres over
5 clean minutes, exits were 134 for Tetragon and 131 for the agent; execs
were 30 and 30; exported lines were the same 103 backend exits, with the
pg_isready probe left out by both.

Three bugs were found and fixed on the way:

- The RHEL 9 field offset.
- Processes scanned before the pod list was known stayed on the host.
- The exec-probe filter was missing.

**Known difference:** `tetragon_process_cache_size` is about 600 where
Tetragon reports 2 000–3 000. Tetragon keeps exited processes until their
children are gone; the agent drops a process when it exits. No dashboard
alerts on the value.

**Memory:**

- k3s node: today's `artemis-sensor` (34 MiB) and `tetragon-agent` (101 MiB)
  become one agent of about 40 MiB.
- VM: Tetragon (149 MiB) goes, and the agent stays near 30–45 MiB.

### Rollout

- **Chart 0.10.1** (`deploy/chart-0.10.1/`): the new value
  `agent.rust.runtime: native`.
  - Drops the `tetragon-agent` container and its volumes.
  - Sets `ARTEMIS_RUNTIME=native`.
  - Adds `SYS_PTRACE`, so the agent can read other users' `/proc/<pid>/exe`.
  - The default stays `tetragon`.
- **VM `install.sh --runtime native|tetragon`** (default `native`). Native
  does not run the Tetragon container and adds a drop-in that gives the
  unit the eBPF capabilities.

### Cutover (2026-10-27)

- **lab-k3s:** Helm release `unified-agent` rev 29, chart 0.10.1,
  `agent.rust.runtime=native`, image shadow.69. The DaemonSet pod is now
  `vizier-pem-pem`, `agent-profiler` and `artemis-sensor`.
  **Rollback:** `helm rollback unified-agent 28`.
- **jump2:** `install.sh --runtime native`. `artemis-modules` now runs
  the profiler only. **Rollback:** `install.sh … --runtime tetragon`.
- After the cutover, `tetragon_events_total` keeps its rate on both clusters
  (k3s ≈ 785 exec/min, VM ≈ 750/min) and the event lines keep arriving in
  Loki. The shadows are removed.

## 7b: CPU profiles from the agent

`ARTEMIS_PROFILER=native` turns on the agent's own sampling profiler
(`crates/agent/src/profiler/`). It sends the same series as today's Alloy
`pyroscope.ebpf` to the same Pyroscope push endpoint:

- profile type `process_cpu:cpu:nanoseconds:cpu:nanoseconds`;
- the same labels: on k8s `service_name`, `namespace`, `pod`, `container`,
  `project`, `env` and `version` per container; on a VM
  `service_name="ebpf/vm/<executable>"`;
- `otel_scope_name="artemis-sensor"`, so the source of a series can be told
  apart.

### How it works

- **Sampling:** one `perf_event_open` per CPU (`cpu-clock`), with a fixed
  period of 1/19 s of CPU per sample. Each sample therefore weighs exactly
  what the profile says. Frequency mode's adaptive period over-counted busy
  processes by 20–45%.
- **Stack capture:** the kernel callchain, the user registers, and 32 KiB of
  user stack. Each ring buffer is drained every 100 ms; `poll` spun and cost
  half the profiler's CPU.
- **Unwinding:** in user space with `framehop`, using each module's
  `.eh_frame`. Where a module has no `.eh_frame` (Go), it falls back to
  frame pointers.
- **Symbols:** Go's own table (`pclntab`, Go 1.2 to 1.18+) comes first,
  then `.symtab` and `.dynsym`, then `/proc/kallsyms`. Go's table is found
  in this order:
  1. by its section, `.gopclntab` or, with external linking,
     `.data.rel.ro.gopclntab`;
  2. by the symbols `runtime.pclntab` and `runtime.epclntab`;
  3. by its header in the read-only data, for stripped distro builds such
     as containerd.
- **Memory:** binaries are mapped, not copied. The symbol index keeps
  `(start, size, name offset)` only, and its pages are given back.
- **Interpreters:** processes whose executable matches `INTERPRETERS` are
  not profiled by the agent (`python*`, `pybin`, `java`, `node`,
  `beam.smp`, `ruby*`, `php*`, `perl`, `dotnet`; overridable with
  `ARTEMIS_PROFILER_EXCLUDE`). Today's Alloy reads those runtimes' own
  frames: Python functions, HotSpot methods, V8 and BEAM. The agent shows
  only the interpreter's C frames, so per the plan Alloy stays for exactly
  these processes, and no process is profiled twice.

### Verification

Each comparison ran the shadow beside today's profiler and used profcmp per
service: CPU seconds, `[unknown]` share, distinct names, and how many of
today's top 10 functions (by self time) the agent also shows.

- **CPU against the kernel** (VM, same 5 minutes, `/proc/<pid>/task/*/stat`):

  | Process | Kernel (s) | Agent (s) | Today's Alloy (s) |
  |---|---|---|---|
  | clickhouse | 29.4 | 29.5 | 11.3 |
  | loki | 15.2 | 16.4 | 10.8 |
  | alloy | 7.4 | 7.3 | 12.4 |
  | prometheus | 27.4 | 31.5 | 20.5 |

  The agent is closer to the kernel than today's profiler.
- **VM, hybrid** (the agent plus the interpreter-only Alloy against today, 10
  minutes):
  - prometheus, loki, node_exporter, unified-storage and java: 10/10 of
    today's top functions; k3s 7/10; console-api 9/10.
  - TaniumTSDB: from 97.8% `[unknown]` to 0%.
  - Short-lived processes appear only in the agent's profiles (runc, rpm,
    bash, xtables), because today's profiler misses them.
- **k3s:**
  - CPU per service is close to today's: unified-agent 15.3 vs 17.7 s,
    longhorn 4.7 vs 3.4, instance-manager 5.2 vs 4.3, promtail 8.0 vs 9.3.
  - Every service today shows is there except `prometheus-node-exporter`,
    which has no samples in either.
  - The interpreter-only Alloy (`deploy/shadow-profiler-interp.yaml`) sends
    demo-inventory, demo-orders and demo-payments with today's labels.
- **Two findings on k8s:**
  - The runtime's default AppArmor profile lets a confined container read
    `/proc/<pid>/{exe,maps}` only of peers under the same profile. Without
    a change, privileged pods (longhorn, vizier-pem, agent-profiler) had no
    stacks. The agent container now runs with AppArmor `Unconfined`, like
    today's `agent-profiler`, which is privileged.
  - The agent's own process reads `/` in its cgroup namespace. Its
    container is found from `POD_UID` and the kubelet's termination-log
    mount.

### Cost (same hosts, today vs hybrid)

| | CPU (cores) | Memory |
|---|---|---|
| VM, today's Alloy profiler | 0.013 | 400 MiB (160 anon, 240 file) |
| VM, hybrid | 0.006 Alloy + profiler not measurable in the agent's 0.003 | Alloy 147 MiB (98 anon), agent +36 MiB anon + reclaimable file pages |
| k3s, today (agent + agent-profiler) | 0.019 | 346 MiB working set, 147 MiB RSS |
| k3s, hybrid | 0.0185 | 254 MiB working set, 113 MiB RSS |

### Rollout

- **Chart 0.10.2** (`deploy/chart-0.10.2/`): the new value
  `agent.rust.profiler: native`.
  - Sets `ARTEMIS_PROFILER=native` and adds `SYSLOG` for kernel symbols.
  - Sets AppArmor to `Unconfined` for the agent container.
  - Rewrites `agent-profiler`'s config: a `discovery.process` join on
    today's pod targets that keeps only the interpreter executables, so
    their series keep today's labels.
  - The default stays `module`.
- **VM `install.sh --profiler native|module`** (default `native`).
  - Writes `ARTEMIS_PROFILER=native` and `ARTEMIS_PROFILER_TARGETS`, which
    is the Alloy keep rule in `profiler.alloy`.
  - Adds a drop-in with `CAP_PERFMON CAP_SYSLOG CAP_SYS_ADMIN` and
    `MemoryHigh=192M`/`MemoryMax=256M`.
  - With `native`, give the agent `limits.memory: 256Mi`, because the
    profiled binaries' pages count against it (they are reclaimable).

### Cutover (2026-10-27)

- **lab-k3s:** Helm release `unified-agent` rev 31, chart 0.10.2,
  `agent.rust.profiler=native`, image shadow.72, agent `limits.memory`
  256Mi. **Rollback:** `helm rollback unified-agent 29`.
- **jump2:** `install.sh --runtime native --profiler native`.
  **Rollback:** `install.sh … --profiler module`.
- After the cutover, both clusters push every 15 s with no lost samples and
  no push errors.
  - The agent's series (`otel_scope_name="artemis-sensor"`) cover every
    service.
  - Alloy's series carry data only for interpreters: java, node, beam.smp
    and the python processes on the VM; demo-inventory, demo-orders and
    demo-payments on k3s.
  - The shadows are removed.

## 7c: Beyla stays a Go module (2026-10-27)

Beyla is not replaced.

- **Nothing to compare against.** Beyla runs on neither cluster that sends
  to the hub: lab-k3s has `agent.ebpfApm: false`, and jump2 used
  `config.no-ebpf-apm.alloy`. Phase 7 replaces a module only after a
  side-by-side comparison shows the replacement covers all of it.
- **TLS is out of scope.** Matching Beyla includes reading HTTP inside TLS
  connections, and plaintext capture of TLS is not something this agent
  builds.

Where `ebpfApm` is on (the chart default), Beyla keeps running. Its spans go
to the agent's OTLP intake, which applies Beyla's naming rules (`intake.rs`,
phase 4). Phase 7 is complete: Tetragon is replaced, and the profiler is
replaced except for interpreters.

Correction (2026-10-27): charts up to 0.10.5 did not keep Beyla. Rust mode
removes `agent-telemetry`, the Alloy that hosted `beyla.ebpf`, so `ebpfApm`
did nothing there. Chart 0.10.6 adds `templates/artemis-beyla.yaml`: its own
DaemonSet whose Alloy holds only `beyla.ebpf` and exports to the agent's
intake on `HOST_IP:34317`. `agent.rust.beyla.nodes` limits it to some nodes
(a canary), and `agent.rust.beyla.contextPropagation` overrides
`agent.contextPropagation` for it. Because it runs in its own pod, an EDR
that stops Beyla does not stop the agent. Changing `ebpfApm` or
`rust.beyla` does not restart the agent's DaemonSet. First used on AKS
demo-prod, node `vmss00000n`.

Beyla's context propagation is off by default there
(`agent.rust.beyla.contextPropagation: disabled`). With "headers" it attaches
sock_ops/sk_msg to every socket on the node. Sends then go through
`tcp_bpf_sendmsg`, past the agent's `tcp_sendmsg` probe, and most client
requests on that node went uncaptured (measured on vmss00000n: 4.6
unmatched responses/s with it, 0.9 without). Beyla traces then do not join
across services.

The same day on AKS (kernel 6.6), the agent's own HTTP capture matched
nothing, for two reasons:

- From 5.19, `tcp_recvmsg`/`udp_recvmsg` lost `nonblock`, so the fifth
  argument is the `addr_len` pointer, not the flags. Its address bits read as
  PEEK/TRUNC and most receives were skipped.
- A kretprobe runs at most maxactive (≈10) instances at once. 22 mongod
  threads blocked in `tcp_recvmsg` used them all, and receives across the
  node went uncaptured. Receives are now captured at `tcp_cleanup_rbuf`,
  inside `tcp_recvmsg`; the kretprobe is the fallback.

Sends are timed at `tcp_sendmsg` entry, and the reader holds events for 20
ms to put them in time order. A response without a captured request is
logged once a minute (ports and byte counters only).

DNS on CoreDNS (shadow.86, 2026-10-28): CoreDNS answers on one dual-stack
`[::]:53` socket. A query arrives with the peer as `::ffff:a.b.c.d`, but
`udpv6_sendmsg` hands a mapped destination to `udp_sendmsg` as a
`sockaddr_in`, so the query and its answer hashed to two flows and every
answer was "unmatched" (about 1-4/s per node). `udp_peer` now folds mapped
addresses to IPv4; unmatched responses on AKS dropped to 0 and server-side
DNS is captured (node o: 42 to 65 DNS requests per 30 s).

Service map: hub chart 1.2.1 sets the servicegraph connector's
`virtual_node_peer_attributes` (`hub.servicegraphPeerAttributes`), so a
dependency nothing instruments is named from its callers' client spans
(`db.namespace`, `service.peer.name`, `server.address`, ...) instead of
"unknown": on demo-prod `isuzu_id_iso`, `gemini_bms_iso`, `mongo`,
`redis-service`. A MongoDB database named like its caller (rocketchat's
`rocketchat`) shows as a self edge.
