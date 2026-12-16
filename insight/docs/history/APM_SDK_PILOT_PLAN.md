# APM SDK pilot: Datadog-depth traces for one service

Status: draft for approval (2026-11-10). Nothing changes until approved.

## Why

Every span in the hub today comes from the agent's own eBPF capture
(`telemetry.sdk.name=artemis-sensor`). That sees a process from outside: one
span per request in and one per call out, with method, path, status and peer.
It cannot see what happens inside the process, so a trace has one to a few
spans, and a 500 carries no exception and no stack.

Datadog's `osp-mra` trace has 18 spans (`expressInit`, `corsMiddleware`,
`jsonParser`, `bound dispatch`, `<anonymous>`, the outgoing calls) and its
Error Tracking names `NotFoundException in core/router/routes-resolver.js`.
That depth comes from a tracing library running inside the Node.js process.
The OpenTelemetry equivalent gives the same depth without a vendor.

## What already exists (no new building blocks)

- **Agent:** an SDK intake on every node, OTLP over gRPC `:34317` and HTTP
  `:34318` on the node IP, protobuf only (`intake.rs`). It adds the pod's
  Kubernetes metadata and Artemis tags and passes spans through untouched.
- **No double counting:** a pod labelled `artemis.example.com/instrumentation: sdk`
  gets no eBPF spans from the agent (`spans.rs`), so the SDK's spans replace them.
- **Our UI:** the trace panel already shows the flame graph, waterfall, span
  list, map and % exec time, plus span events (`exception.type`,
  `exception.message`, `exception.stacktrace`). Error Tracking already groups
  by exception and the stack reader (13.2) already parses Node.js frames.
  Nothing in Artemis Insight needs to change.

## Pilot

**Service:** `orders-api` on `demo-prod`. It is Node.js, its cluster's
agent is live, and it is not production.

**What the app team adds (one image change, one manifest change):**

1. Dependencies: `@opentelemetry/api`, `@opentelemetry/auto-instrumentations-node`.
2. Start command: `node --require @opentelemetry/auto-instrumentations-node/register <entry>.js`.
3. Environment on the Deployment:

   ```yaml
   env:
     - name: HOST_IP
       valueFrom: { fieldRef: { fieldPath: status.hostIP } }
     - name: OTEL_EXPORTER_OTLP_ENDPOINT
       value: http://$(HOST_IP):34318
     - name: OTEL_EXPORTER_OTLP_PROTOCOL
       value: http/protobuf
     - name: OTEL_SERVICE_NAME
       value: orders-api          # the name it has today, so history continues
     - name: OTEL_TRACES_EXPORTER
       value: otlp
     - name: OTEL_METRICS_EXPORTER
       value: none
     - name: OTEL_LOGS_EXPORTER
       value: none
     - name: OTEL_NODE_DISABLED_INSTRUMENTATIONS
       value: fs,dns,net            # noisy, adds nothing a reader uses
   ```

4. Pod label `artemis.example.com/instrumentation: sdk`.
5. If the namespace has an egress NetworkPolicy, allow TCP 34318 to the node IP.

**What we do:**

- Confirm that the intake is on in the `demo-prod` agent and that the agent
  counts the pod's batches (`artemis_sensor_*` intake counters).
- After the rollout, check one hour of data:
  - traces carry `telemetry.sdk.name=opentelemetry`, with Express middleware
    and outgoing HTTP/DB spans;
  - errors carry exception events, and Error Tracking names the exception and
    the failing frame;
  - RED, the service map and SLOs are unbroken (span metrics are generated
    from the SDK's spans the same way);
  - the agent's memory and the hub's trace volume increase are measured,
    because the SDK sends every span, not only the notable ones the agent keeps.
- Report the result with a before and after of the same endpoint.

## Decisions for you

1. **Pilot service:** `orders-api` on `demo-prod` as proposed, or another
   (for example a daicast-prod service if that team is easier to reach).
2. **Who asks the app team:** you, or a ready-to-send note from me.
3. **Sampling:** all spans during the pilot (to measure volume), then decide
   whether to sample before wider rollout. OpenTelemetry samples at the head,
   so a ratio below 100% also drops some errors. The alternative is tail
   sampling in the hub, which is separate work.

## Not in the pilot

- **Profiles from the app** (Node heap, wall time, "CPU starvation" insights).
  The agent has no profile intake. CPU flame graphs keep coming from the eBPF
  profiler. A Pyroscope intake on the agent is its own phase.
- **Other languages.** Java, .NET, Python and Go have equivalent
  auto-instrumentation; the same five steps apply once the pilot is judged.
