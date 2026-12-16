# Paired Artemis and Pyroscope profile service benchmark

Run from the repository root on a Docker host or Colima VM with at least four logical CPUs and 4 GiB RAM. The controller checks that no unrelated containers are running. It verifies source hashes in the builder image, matches the builder binary hash to the runtime image and archives the source and configuration used for the result.

~~~sh
docker buildx bake --load -f - <<'EOF'
{"group":{"default":{"targets":["source","runtime"]}},"target":{"source":{"context":".","dockerfile":"deploy/docker/Dockerfile","target":"builder","tags":["artemis-profiles-source:phase7"]},"runtime":{"context":".","dockerfile":"deploy/docker/Dockerfile","target":"profiles-runtime","tags":["artemis-profiles:phase7-benchmark"]}}}
EOF
docker build -f deploy/docker/Dockerfile --target development -t artemis-profiles-fixture:dev .
docker pull grafana/pyroscope:2.4.3@sha256:bf667534cd403320573063894e3faba20a5a5d1bfb92eddaecfabeb2446c502b
python3 benchmarks/profiles_service.py --output artifacts/profile-service-benchmark
python3 benchmarks/summarize_profiles_service.py artifacts/profile-service-benchmark > artifacts/profile-service-benchmark/summary.json
~~~

Each case uses a fresh named volume and private loopback. Both engines have a two-CPU quota and 1 GiB memory limit. The separate Python driver has one CPU and 256 MiB. The matrix runs five repetitions at 128, 512 and 2,048 measured profiles with alternating case order. The warmup adds 32 profiles. Each synthetic pprof contains eight two-frame stacks and one sample type, either CPU nanoseconds or live-heap bytes. Pushes carry 16 profiles as gzip Connect protobuf. They are byte-identical for the paired engines.

The driver records the native ACK window. Artemis syncs the WAL before ACK. Pyroscope uses its single-replica v1 ingester with filesystem storage. After its native ACK window, the driver invokes IngesterService/Flush and checks that the sum of profile counts in published local block metadata equals the full corpus. It also checks the metadata's file list. The report keeps that measurement separate from native ACK latency. [Pyroscope v1 ingester behavior](https://grafana.com/docs/pyroscope/latest/reference-pyroscope-architecture/components/ingester/)

The controller sends SIGKILL after each engine's stated storage boundary and restarts the same container on its volume. The recovery driver queries every input window and checks the exact leaf names and values against the generator. Every profile has a unique leaf. After this validation and 32 untimed queries, the driver measures 160 CPU and heap graph queries and verifies each result. It reports decoded response bytes, client round trips, process CPU and I/O, sampled RSS, logical and allocated volume bytes and recovery time.

The test uses OS caches, local filesystem storage, one tenant and a sequential client. It measures process restart and a visible block boundary for Pyroscope v1. A Pyroscope v2 segment-writer or a power-loss comparison needs a separate experiment. Artemis and Pyroscope also retain different physical data and indexes at the measured lifecycle points. Results apply to the pinned configurations and corpus sizes.
