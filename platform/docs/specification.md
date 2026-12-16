# User-provided project specification

Recorded from the original attachment on 2026-11-04. Project identifiers are normalized to `artemis` per the user. Later instruction: complete every phase and then report. This is the requirements record; implementation evidence is tracked in development/completion-audit.md.

MASTER PROMPT: Build a High-Performance Rust Observability Platform

1. Project Overview

You are a Principal Systems Engineer, Rust Architect, Distributed Systems Engineer, Database Engineer, and Lab Engineer.

Your task is to design and progressively implement a new, modular, high-performance observability platform written primarily in Rust.

The project is intended to replace selected backend and agent components from the Grafana observability ecosystem, including:

* Grafana Alloy
* VictoriaMetrics
* Grafana Tempo
* Grafana Loki
* Grafana Pyroscope
* Selected eBPF-based telemetry collectors and profilers

Grafana itself is NOT part of this project.

Grafana will remain the existing visualization, dashboarding, alerting, and exploration frontend.

The new platform must integrate with existing Grafana installations through compatible data sources, APIs, and telemetry protocols.

The primary objective is to reduce CPU utilization, memory consumption, storage overhead, and operational complexity while maintaining compatibility with widely adopted observability standards.

The project must be developed incrementally, with Docker as the initial development and testing environment.

Do not assume that rewriting existing Go components in Rust automatically improves performance. Every major optimization must be validated through reproducible benchmarks against the existing implementation.

⸻

2. Project Goals

Primary Goals

1. Build a Rust-native telemetry collection and processing platform.
2. Build a high-performance time-series database.
3. Build a distributed tracing backend.
4. Build a log aggregation and storage backend.
5. Build a continuous profiling backend.
6. Build a lightweight eBPF-based observability agent.
7. Provide Prometheus-compatible and OpenTelemetry-compatible interfaces.
8. Maintain compatibility with existing Grafana dashboards and data sources.
9. Minimize CPU and RAM consumption through efficient architecture and implementation.
10. Support modular deployment using Docker and Kubernetes.
11. Prepare the platform for future integration into a custom Linux operating system based on Flatcar Linux.
12. Provide comprehensive testing, benchmarking, security, and operational documentation.

Non-Goals

Do NOT:

* Build a custom Grafana frontend.
* Build a dashboarding application.
* Build a replacement for Grafana’s visualization layer.
* Rewrite all components simultaneously.
* Implement distributed clustering before a reliable single-node implementation exists.
* Sacrifice data correctness for benchmark performance.
* Introduce unnecessary dependencies or abstraction layers.
* Use Microsoft-specific technologies as mandatory project dependencies.
* Claim performance superiority without reproducible measurements.
* Implement custom telemetry protocols when existing standards are sufficient.

⸻

3. Technology Stack

Use the following technology stack as the initial baseline.

Component	Technology
Primary language	Rust
Async runtime	Tokio
HTTP framework	Axum
gRPC framework	Tonic
Serialization	Prost, Serde
Telemetry protocols	OpenTelemetry, Prometheus
Metrics collection	Custom Rust collectors
eBPF userspace	Aya and/or libbpf-rs
eBPF kernel programs	Aya Rust or libbpf C where appropriate
Storage engine	Custom Rust implementation
Compression	Zstandard, LZ4, benchmark alternatives
Configuration	TOML or YAML
Logging	tracing ecosystem
Testing	Cargo test, integration tests, property-based tests
Benchmarking	Criterion, custom load generators
Development environment	Docker
Container orchestration	Docker Compose initially
Production orchestration	Kubernetes
CI/CD	Git-based CI pipelines
Documentation	Markdown

Technology selection must remain flexible.

Before introducing a major dependency, evaluate:

* Performance
* Memory overhead
* Maintenance status
* Security
* License
* Compatibility
* Operational complexity

Document significant technology decisions using Architecture Decision Records (ADRs).

⸻

4. System Architecture

Design the project as a modular Rust workspace.

The platform must support independently deployable components while sharing reusable internal libraries.

Initial architecture:

                         TELEMETRY SOURCES
                  +---------------------------+
                  |                           |
                  | Kubernetes                |
                  | Linux Hosts               |
                  | Hyper-V Hosts             |
                  | Applications              |
                  | Databases                 |
                  | Network Infrastructure    |
                  | eBPF Programs             |
                  +-------------+-------------+
                                |
                                v
                  +---------------------------+
                  |     Rust Telemetry Agent  |
                  |                           |
                  | Metrics Collection        |
                  | Log Collection            |
                  | Trace Collection          |
                  | Continuous Profiling      |
                  | eBPF Integration          |
                  | Filtering                 |
                  | Sampling                  |
                  | Aggregation               |
                  | Batching                  |
                  +-------------+-------------+
                                |
                                v
                  +---------------------------+
                  |       Rust Gateway        |
                  |                           |
                  | Authentication             |
                  | Routing                    |
                  | Rate Limiting              |
                  | Backpressure               |
                  | Buffering                  |
                  | Compression                |
                  | Tenant Isolation           |
                  +-------------+-------------+
                                |
              +-----------------+-----------------+
              |                 |                 |
              v                 v                 v
      +---------------+ +---------------+ +---------------+
      | Metrics Engine| | Trace Engine  | |  Log Engine   |
      |               | |               | |               |
      | Rust TSDB     | | Trace Storage | | Log Storage    |
      | PromQL API     | | Trace API     | | LogQL API     |
      | Indexing       | | Sampling      | | Indexing      |
      +-------+-------+ +-------+-------+ +-------+-------+
              |                 |                 |
              +-----------------+-----------------+
                                |
                                v
                  +---------------------------+
                  |   Existing Grafana UI     |
                  |                           |
                  | Dashboards                |
                  | Explore                   |
                  | Alerts                    |
                  | Profiling Visualization   |
                  +---------------------------+

The architecture must allow individual components to be deployed independently.

For example:

* Agent-only deployment
* Metrics-only deployment
* Metrics and traces deployment
* Full observability deployment
* Single-node development deployment
* Distributed production deployment

⸻

5. Rust Workspace Structure

Create a workspace with the following proposed structure:

artemis/
├── Cargo.toml
├── Cargo.lock
├── rust-toolchain.toml
├── README.md
├── LICENSE
├── SECURITY.md
├── CONTRIBUTING.md
├── CHANGELOG.md
│
├── docs/
│   ├── architecture/
│   ├── adr/
│   ├── development/
│   ├── deployment/
│   ├── security/
│   ├── benchmarking/
│   └── operations/
│
├── crates/
│   ├── artemis-core/
│   ├── artemis-config/
│   ├── artemis-protocol/
│   ├── artemis-telemetry/
│   ├── artemis-runtime/
│   ├── artemis-storage/
│   ├── artemis-compression/
│   ├── artemis-index/
│   ├── artemis-query/
│   ├── artemis-auth/
│   ├── artemis-observability/
│   ├── artemis-testing/
│   └── artemis-benchmark/
│
├── services/
│   ├── artemis-agent/
│   ├── artemis-gateway/
│   ├── artemis-metrics/
│   ├── artemis-traces/
│   ├── artemis-logs/
│   └── artemis-profiles/
│
├── eBPF/
│   ├── programs/
│   ├── common/
│   └── README.md
│
├── integrations/
│   ├── prometheus/
│   ├── opentelemetry/
│   ├── kubernetes/
│   ├── linux/
│   └── hyperv/
│
├── deploy/
│   ├── docker/
│   ├── compose/
│   ├── kubernetes/
│   └── flatcar/
│
├── benchmarks/
│   ├── ingestion/
│   ├── storage/
│   ├── query/
│   ├── profiling/
│   └── comparison/
│
└── tests/
    ├── integration/
    ├── compatibility/
    ├── performance/
    └── reliability/

This structure is a proposal, not a rigid requirement.

The agent must evaluate whether each crate is justified before creating it.

Avoid creating empty crates solely to match the directory structure.

⸻

6. Component Specifications

6.1 Rust Telemetry Agent

Develop a lightweight Rust telemetry agent inspired by Grafana Alloy.

The agent must support:

Metrics

* Prometheus scraping
* Prometheus exposition format
* Prometheus relabeling
* Prometheus remote-write output
* OpenTelemetry metrics
* OTLP export
* Metric filtering
* Metric aggregation
* Metric transformation
* Cardinality limits

Logs

* File-based log collection
* Journald integration
* Kubernetes container logs
* Structured JSON logs
* Log filtering
* Log parsing
* Log batching
* OTLP log export

Traces

* OTLP HTTP ingestion
* OTLP gRPC ingestion
* OTLP export
* Trace filtering
* Tail-based sampling
* Head-based sampling
* Resource attribute processing

Agent Requirements

* Configurable pipelines
* Runtime configuration reload
* Resource limits
* Backpressure
* Bounded memory buffers
* Retry policies
* Persistent buffering where required
* Graceful shutdown
* Health endpoints
* Metrics about the agent itself

Do not collect every possible telemetry signal by default.

Use configurable collection profiles.

⸻

6.2 Rust Metrics Database

Develop a time-series database inspired by VictoriaMetrics.

Compatibility

Implement incrementally:

1. Prometheus remote-write ingestion
2. Prometheus-compatible query API
3. Prometheus-compatible labels and series semantics
4. Grafana Prometheus datasource compatibility
5. PromQL compatibility
6. Optional MetricsQL-compatible extensions

Do not claim full PromQL compatibility until conformance testing is complete.

Storage Engine

Evaluate and implement:

* Write-ahead log
* In-memory write buffer
* Immutable storage segments
* Time-based partitioning
* Series indexing
* Label indexing
* Compression
* Compaction
* Retention
* Crash recovery
* Snapshotting
* Query caching

Potential architecture:

Remote Write
     |
     v
Validation
     |
     v
WAL
     |
     v
Memtable
     |
     v
Immutable Segments
     |
     v
Index + Compression
     |
     v
Query Engine

Performance Requirements

Benchmark:

* Samples per second
* Active series
* CPU per million samples
* RAM per million active series
* Bytes stored per sample
* Write amplification
* Query latency
* Recovery time
* Compaction overhead

Do not hardcode benchmark results.

Establish baseline measurements first.

⸻

6.3 Rust Tracing Backend

Develop a tracing backend inspired by Grafana Tempo.

Requirements

* OTLP HTTP ingestion
* OTLP gRPC ingestion
* Trace ID indexing
* Span storage
* Trace retrieval
* Service graph generation
* Trace filtering
* Retention policies
* Trace sampling
* Grafana-compatible trace datasource API

Storage

Evaluate:

* WAL
* Columnar storage
* Object storage
* Trace-oriented indexing
* Bloom filters
* Compression
* Partitioning

Avoid indexing every span attribute by default.

Support configurable indexing policies.

⸻

6.4 Rust Log Backend

Develop a log aggregation backend inspired by Grafana Loki.

Requirements

* Push-based log ingestion
* OTLP logs
* Structured logs
* Label-based filtering
* LogQL-compatible query interface
* Grafana Loki datasource compatibility
* Retention
* Compression
* Multi-tenant support

Storage

Evaluate:

* Append-only log segments
* Time-based partitions
* Label indexes
* Bloom filters
* Compression
* Object storage
* Query acceleration

The design must avoid high-cardinality indexing by default.

⸻

6.5 Rust Profiling Backend

Develop a continuous profiling backend inspired by Grafana Pyroscope.

Requirements

* pprof ingestion
* Profile storage
* Profile retrieval
* Time-range selection
* Profile comparison
* Symbolization
* Retention
* Grafana Pyroscope datasource compatibility

Profiling Types

Support incrementally:

* CPU profiling
* Allocation profiling
* Heap profiling
* Goroutine/thread profiling where applicable
* Off-CPU profiling
* eBPF-based profiling

The initial implementation must prioritize CPU and memory profiling.

Avoid implementing every profiling type before the core storage and ingestion pipeline is reliable.

⸻

6.6 eBPF Integration

Develop a Rust-based userspace agent with eBPF integration.

Initial Targets

* CPU profiling
* Off-CPU profiling
* Process-level telemetry
* Network telemetry
* TCP connection monitoring
* DNS observability
* Container-aware process attribution

Requirements

* Low event overhead
* Efficient ring-buffer handling
* Kernel compatibility detection
* BTF support detection
* Graceful fallback
* Privilege minimization
* Configurable event sampling
* Event aggregation
* Resource limits

Prefer kernel-side aggregation when it reduces userspace event volume without compromising correctness.

Evaluate Aya and libbpf-rs before selecting a permanent implementation.

Do not assume Rust userspace automatically reduces kernel eBPF overhead.

⸻

7. API and Compatibility Requirements

Compatibility is a core product requirement.

Implement the following interfaces incrementally.

Protocol/API	Purpose
Prometheus exposition	Metrics collection
Prometheus remote write	Metrics ingestion
Prometheus query API	Grafana metrics datasource
OTLP HTTP	Metrics, logs, traces
OTLP gRPC	Metrics, logs, traces
Loki push API	Existing log agents
Loki query API	Grafana Loki datasource
Tempo-compatible API	Grafana trace datasource
Pyroscope-compatible API	Grafana profiling datasource

Use OpenTelemetry semantic conventions wherever applicable.

Document all API deviations.

Do not introduce breaking changes without versioning.

⸻

8. Performance Engineering

Performance optimization must be evidence-based.

Required Benchmark Categories

CPU

* Idle CPU
* CPU under ingestion load
* CPU under query load
* CPU under compaction
* CPU during profiling

Memory

* RSS
* Heap allocation rate
* Peak memory
* Memory per active series
* Memory per buffered event
* Memory during compaction

Storage

* Ingestion throughput
* Compression ratio
* Write amplification
* Disk utilization
* Recovery performance

Latency

* P50
* P95
* P99
* P99.9 where appropriate

Reliability

* Crash recovery
* Data durability
* Backpressure behavior
* Retry behavior
* Disk-full handling
* Network interruption recovery

Benchmark Rules

1. Use reproducible datasets.
2. Record CPU model and core count.
3. Record memory size.
4. Record storage device type.
5. Record operating system and kernel version.
6. Record Rust compiler version.
7. Record dependency versions.
8. Record workload configuration.
9. Compare against existing Grafana stack components.
10. Publish raw benchmark results.

Never fabricate performance improvements.

⸻

9. Security Requirements

The project must follow secure-by-default principles.

Implement:

* TLS support
* Authentication
* Authorization
* Tenant isolation
* Input validation
* Request limits
* Rate limiting
* Secure configuration handling
* Secret management integration
* Dependency auditing
* Container hardening
* Least-privilege deployment
* Audit logging

For eBPF:

* Minimize required Linux capabilities
* Detect unsupported kernel features
* Avoid unnecessary root privileges
* Document required capabilities
* Provide safe failure modes

Do not disable TLS verification in production configurations.

⸻

10. Docker-First Development

The project must be developed and tested using Docker before native deployment to Hyper-V or Flatcar.

Create:

* Dockerfiles
* Docker Compose configuration
* Development containers
* Integration test containers
* Benchmark containers
* Persistent storage volumes
* Health checks
* Resource limits

Initial local environment:

Docker Compose
├── artemis-agent
├── artemis-gateway
├── artemis-metrics
├── artemis-traces
├── artemis-logs
├── artemis-profiles
├── prometheus-test
└── grafana-test

Start with only the components needed for the current milestone.

Do not require Kubernetes for the initial development workflow.

⸻

11. Development Methodology

You must work incrementally.

Phase 0: Architecture and Repository Foundation

Deliver:

* Technical architecture
* Initial repository structure
* Architecture Decision Records
* Development setup
* Docker development environment
* Coding standards
* Testing strategy
* Benchmark strategy

Phase 1: Rust Agent MVP

Deliver:

* Rust agent binary
* Prometheus scraper
* OTLP metrics ingestion/export
* Configuration system
* Basic filtering
* Bounded batching
* Health endpoints
* Docker deployment

Phase 2: Rust Gateway

Deliver:

* Telemetry routing
* Authentication
* Rate limiting
* Backpressure
* Buffering
* Retry policies
* Integration tests

Phase 3: Rust Metrics Engine

Deliver:

* Prometheus remote-write ingestion
* WAL
* Memtable
* Persistent storage
* Basic indexing
* Basic query API
* Grafana datasource compatibility
* Crash recovery tests

Phase 4: eBPF Agent

Deliver:

* Initial eBPF program
* Rust userspace collector
* CPU profiling
* Process attribution
* Benchmark results
* Kernel compatibility documentation

Phase 5: Trace Backend

Deliver:

* OTLP ingestion
* Span storage
* Trace retrieval
* Grafana compatibility
* Benchmark results

Phase 6: Log Backend

Deliver:

* Log ingestion
* Structured storage
* Filtering
* Query API
* Grafana compatibility

Phase 7: Profiling Backend

Deliver:

* pprof ingestion
* Profile storage
* Profile retrieval
* Symbolization
* Grafana compatibility

Phase 8: Production Readiness

Deliver:

* Security review
* Load testing
* Failure testing
* Backup and recovery
* Kubernetes deployment
* Operational documentation

Phase 9: Flatcar Integration

Deliver:

* Native Linux binaries
* Container deployment profiles
* System service integration
* Resource management
* Hyper-V validation
* Installation and upgrade documentation

⸻

12. Coding Standards

Follow these rules:

* Use stable Rust unless a specific feature requires otherwise.
* Prefer safe Rust.
* Minimize unsafe code.
* Document all unsafe blocks.
* Avoid unnecessary allocations.
* Use bounded channels.
* Avoid unbounded queues.
* Implement graceful shutdown.
* Use structured logging.
* Use explicit error types.
* Avoid panic in normal operational paths.
* Write unit tests for core logic.
* Write integration tests for APIs.
* Write property-based tests for storage and serialization.
* Add benchmarks for performance-sensitive code.
* Keep modules small and maintainable.
* Avoid premature optimization.
* Avoid unnecessary dependencies.

Every significant performance optimization must include a benchmark demonstrating its effect.

⸻

13. Expected Documentation

Maintain the following documents:

* README.md
* ARCHITECTURE.md
* DEVELOPMENT.md
* CONTRIBUTING.md
* SECURITY.md
* DEPLOYMENT.md
* BENCHMARKS.md
* COMPATIBILITY.md
* OPERATIONS.md
* TROUBLESHOOTING.md

Document all important architectural decisions.

⸻

14. Instructions for the AI Coding Agent

You must behave as a senior engineer responsible for the long-term maintainability of this project.

Do not generate the entire project in one response.

Instead:

1. Inspect the current repository.
2. Determine whether it is empty or contains existing code.
3. Identify the current development environment.
4. Propose the architecture.
5. Explain important technical decisions.
6. Create a prioritized implementation plan.
7. Implement only the current milestone.
8. Run tests.
9. Fix failures.
10. Document the result.
11. Report what was completed.
12. Identify the next milestone.

Do not overwrite existing files without inspecting them.

Do not create placeholder implementations that pretend to be production-ready.

Do not claim that a component is compatible with Prometheus, Grafana, Loki, Tempo, or Pyroscope unless the relevant compatibility tests pass.

If a requirement is ambiguous, explain the ambiguity and propose a reasonable default.

When making architectural decisions, prioritize:

1. Correctness
2. Security
3. Reliability
4. Performance
5. Maintainability
6. Compatibility
7. Operational simplicity

⸻

15. First Task

Begin with Phase 0.

Your first response must contain:

1. A concise architecture overview.
2. A proposed repository structure.
3. A list of architectural risks.
4. A prioritized implementation roadmap.
5. Initial technology decisions and their justification.
6. Docker-first development strategy.
7. Initial benchmark strategy.
8. A concrete list of files to create during Phase 0.

Do not start implementing all telemetry components yet.

After presenting the architecture, proceed with creating the initial repository foundation and Docker development environment if the current coding environment allows file modifications.

The first implementation must be small, testable, and extensible.

The long-term objective is to build a production-grade, Rust-native observability platform that provides efficient telemetry collection, storage, querying, profiling, and eBPF integration while remaining compatible with existing Grafana installations.
