# Trace service benchmark

This workload compares the Artemis trace service with the pinned Tempo 3.1.1
monolithic release. Both services receive the same OTLP protobuf bytes. The
driver verifies the complete span, resource and scope data before and after
SIGKILL. Trace ID requests and a resource string selector check the data each
engine returns.

```sh
make traces-benchmark-build
make traces-benchmark TRACES_BENCHMARK_OUTPUT=artifacts/traces-service-run
```

The controller checks the fixture image's Rust source files against the current
workspace and verifies that the fixture and runtime contain the same trace
binary. It freezes the benchmark source, dependency lock, configs and image IDs.
Use a new output directory and keep other containers idle. The run requires
Python 3.11 or newer on the host, Docker, and the Compose plugin.

Each engine runs alone with a two CPU quota, 1 GiB RAM and a fresh named volume.
The Python driver runs in its own one CPU, 256 MiB container. It shares the
server's loopback and PID namespaces and reads the data volume without writing
to it. The controller rotates engine and workload order across five repetitions.
The service runs without published ports. Artemis verifies a bearer credential
while Tempo accepts requests in its private loopback namespace.

The corpus has 128, 1,024 or 4,096 measured traces and 32 warmup traces per case.
Each trace has eight spans, a parent link structure, deterministic attributes
and two services drawn from 16 names. A request carries 16 traces using gzip
level 3. The driver starts the corpus 180 seconds before the run and reuses the
same timestamps and byte checksums for every matching case. Artemis uses a
128 MiB per-tenant accounted byte budget to admit the largest corpus. Both
services retain every span in the fixture.

The ingest phase records native HTTP response latency, offered bytes and accepted
spans. Artemis syncs the journal before acknowledging each retained batch. Tempo
acknowledges admission to its live store. A separate elapsed window waits until
the published Tempo block metadata covers all expected trace objects. The
driver also checks the block timestamps against the fixture. Tempo uses a two
second live-store block interval and a one hour ingestion timestamp tolerance in
this profile. The restart test then kills the service, reuses its volume and
verifies all acknowledged data. Publication and restart establish observed
recovery from process death for this workload. They do not establish equal
power-loss guarantees.

After recovery and exhaustive verification, the driver warms each query path.
It records 512 binary ID lookups and 128 JSON resource selector searches per
case. Search preflight waits for the expected index results before starting
measurement. Tempo routes the bounded search to published backend blocks
with a 40 second query threshold and a two second block-list poll. Each measured
search checks the expected trace IDs independently of result order. Tempo
returns additional span-set and metrics data. The response byte counts make
that cost visible in the search comparison. Filesystem caches remain warm.

Process CPU ticks, RSS and Linux process I/O are sampled in the idle, ingest,
publication and query phases. These counters exclude the driver, filesystem
journal work and VM overhead. The restart time includes Docker and the ready
probe. Logical and allocated sizes cover files present on the volume. The
benchmark uses sequential client requests. Heap allocation instrumentation,
power-loss tests, concurrent ingest/query saturation and distributed deployments
remain separate measurements.
