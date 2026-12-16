// APM › Add Tracing: how an application team adds OpenTelemetry to a service
// so its traces carry framework spans (middleware, handlers, outgoing calls)
// and exceptions with stack traces. The node agent already takes OTLP from
// applications on its node (HTTP 34318, protobuf) and stops its own eBPF
// spans for a pod labelled as SDK-instrumented, so nothing is counted twice.
// docs/APM_SDK_PILOT_PLAN.md has the reasoning.

export type InstrumentLanguage = "node" | "java" | "python" | "dotnet";

export const LANGUAGES: ReadonlyArray<readonly [InstrumentLanguage, string]> = [["node", "Node.js"], ["java", "Java"], ["python", "Python"], ["dotnet", ".NET"]];

export const SDK_LABEL = "artemis.example.com/instrumentation";
export const INTAKE_PORT = 34318;

export interface InstrumentVariant { id: string; label: string; code: string; codeLabel: string }
export interface InstrumentStep { title: string; text: string; code?: string; codeLabel?: string; variants?: InstrumentVariant[] }

/** The chart most Deployments here are rendered from; one value turns tracing on. */
export const HELM_CHART = "generic-service";
export const HELM_SWITCH = "artemisTracing";

/** The env block every language shares, plus the language's own lines. No
 * service name: the node agent names an application's spans by its pod (agent
 * 0.16.6), the same name its own traces carry, so nobody fills one in. */
export function envBlock(language: InstrumentLanguage): string {
  const own: Record<InstrumentLanguage, string[]> = {
    node: ["- name: OTEL_NODE_DISABLED_INSTRUMENTATIONS", "  value: fs,dns,net"],
    java: [],
    python: ["- name: OTEL_PYTHON_LOGGING_AUTO_INSTRUMENTATION_ENABLED", "  value: \"false\""],
    dotnet: [],
  };
  return [
    "env:",
    ...[
      "- name: HOST_IP",
      "  valueFrom:",
      "    fieldRef:",
      "      fieldPath: status.hostIP",
      "- name: OTEL_EXPORTER_OTLP_ENDPOINT",
      `  value: http://$(HOST_IP):${INTAKE_PORT}`,
      "- name: OTEL_EXPORTER_OTLP_PROTOCOL",
      "  value: http/protobuf",
      "- name: OTEL_TRACES_EXPORTER",
      "  value: otlp",
      "- name: OTEL_METRICS_EXPORTER",
      "  value: none",
      "- name: OTEL_LOGS_EXPORTER",
      "  value: none",
      ...own[language],
    ].map((line) => `  ${line}`),
  ].join("\n");
}

const LABEL_BLOCK = ["# Deployment › spec.template.metadata", "labels:", `  ${SDK_LABEL}: sdk`].join("\n");

const NODE_REGISTER = "@opentelemetry/auto-instrumentations-node/register";
/** Pinned, so every pipeline run builds the same tracer. */
export const NODE_PACKAGES = "@opentelemetry/api@1.10.0 @opentelemetry/auto-instrumentations-node@0.83.0";

const LANGUAGE_STEPS: Record<InstrumentLanguage, InstrumentStep[]> = {
  node: [
    { title: "Add it to the Dockerfile", text: "Two lines, nothing in package.json or the code. Install the packages after the existing npm install, in the stage whose node_modules the app runs with. Set NODE_OPTIONS in the last stage, after the build, so it loads the tracer when the app starts and not while it builds.",
      code: `# after the existing npm install
RUN npm install --no-save ${NODE_PACKAGES}

# last stage, after the build, before ENTRYPOINT / CMD
ENV NODE_OPTIONS="--require ${NODE_REGISTER}"`, codeLabel: "Dockerfile" },
  ],
  java: [
    { title: "Add the agent to the image", text: "It traces Spring, JDBC, HTTP clients, Kafka, RabbitMQ, Redis and more, with no code change.",
      code: "ADD https://github.com/open-telemetry/opentelemetry-java-instrumentation/releases/download/v2.32.0/opentelemetry-javaagent.jar /otel/opentelemetry-javaagent.jar\nENV JAVA_TOOL_OPTIONS=\"-javaagent:/otel/opentelemetry-javaagent.jar\"", codeLabel: "Dockerfile" },
  ],
  python: [
    { title: "Add the packages to the image", text: "It installs tracing for the libraries the app already uses (Django, Flask, FastAPI, requests, psycopg, redis and more).",
      code: "RUN pip install opentelemetry-distro opentelemetry-exporter-otlp-proto-http \\\n && opentelemetry-bootstrap -a install", codeLabel: "Dockerfile" },
    { title: "Wrap the start command", text: "Put opentelemetry-instrument in front of the command that starts the app.",
      code: "CMD [\"opentelemetry-instrument\", \"python\", \"app.py\"]\n# gunicorn:\nCMD [\"opentelemetry-instrument\", \"gunicorn\", \"app:app\", \"--workers\", \"4\"]", codeLabel: "Dockerfile" },
  ],
  dotnet: [
    { title: "Add the instrumentation to the image", text: "It traces ASP.NET Core, HttpClient, SqlClient, Entity Framework Core and more, with no code change.",
      code: "RUN apt-get update && apt-get install -y curl unzip \\\n && curl -sSfL https://github.com/open-telemetry/opentelemetry-dotnet-instrumentation/releases/download/v1.9.0/otel-dotnet-auto-install.sh -O \\\n && OTEL_DOTNET_AUTO_HOME=/otel sh ./otel-dotnet-auto-install.sh", codeLabel: "Dockerfile" },
    { title: "Start the app through it", text: "instrument.sh sets things up, then the usual command runs.",
      code: "ENTRYPOINT [\"/bin/sh\", \"-c\", \". /otel/instrument.sh && exec dotnet MyApp.dll\"]", codeLabel: "Dockerfile" },
  ],
};

/** Cases only some applications have, shown folded under the steps. */
export const LANGUAGE_NOTES: Record<InstrumentLanguage, InstrumentStep[]> = {
  node: [
    { title: "The app already uses Datadog (dd-trace)", text: "Remove where dd-trace starts (often a tracer file loaded at startup), or the two tracers record the same calls." },
    { title: "The app already uses Sentry 8 or newer", text: "Sentry runs OpenTelemetry itself, and only one can run. With step 1, Sentry still reports errors but stops recording performance. To keep Sentry's performance view, leave out the NODE_OPTIONS line, install these two packages instead and add the exporter to Sentry's server config.",
      code: `npm install @opentelemetry/sdk-trace-base @opentelemetry/exporter-trace-otlp-proto

// sentry.server.config.ts
import { BatchSpanProcessor } from '@opentelemetry/sdk-trace-base';
import { OTLPTraceExporter } from '@opentelemetry/exporter-trace-otlp-proto';

Sentry.init({
  // ...what is there today
  openTelemetrySpanProcessors: [new BatchSpanProcessor(new OTLPTraceExporter())],
});`, codeLabel: "Sentry" },
    { title: "The Dockerfile already sets NODE_OPTIONS", text: "Put both in one value; a second ENV replaces the first.",
      code: `ENV NODE_OPTIONS="--max-old-space-size=2048 --require ${NODE_REGISTER}"`, codeLabel: "Dockerfile" },
    { title: "Next.js standalone or a bundled server", text: "The last stage holds only what the code imports. Run the install line in the last stage instead.",
      code: `RUN npm install --no-save ${NODE_PACKAGES}`, codeLabel: "Dockerfile" },
    { title: "The image uses pnpm or yarn", text: "Use its own command for the same pinned packages, so it does not rearrange node_modules.",
      code: `RUN pnpm add -w ${NODE_PACKAGES}\n# yarn:\nRUN yarn add ${NODE_PACKAGES}`, codeLabel: "Dockerfile" },
  ],
  java: [
    { title: "The app already loads another Java agent", text: "Only one tracing agent should run. Remove dd-java-agent.jar or elastic-apm-agent.jar from the start command or JAVA_OPTS." },
  ],
  python: [
    { title: "The app already uses Datadog (ddtrace-run)", text: "Replace ddtrace-run in the start command with opentelemetry-instrument; do not run both." },
  ],
  dotnet: [
    { title: "The app already uses the Datadog .NET tracer", text: "Remove its CORECLR_* variables; only one profiler can attach to the runtime." },
  ],
};

/** Every step for one language, in order: the image, then the Deployment. */
export function instrumentSteps(language: InstrumentLanguage): InstrumentStep[] {
  return [
    ...LANGUAGE_STEPS[language],
    { title: "Turn it on in the Deployment", text: "In the same release as the image change, not before: it also tells the node agent to stop its own traces for the pod, so turned on without the tracer the service has no traces at all.",
      variants: [
        { id: "helm", label: `Helm chart ${HELM_CHART}`, codeLabel: "Service values file",
          code: `# the chart adds the node address, the OTEL_* settings and the label\n${HELM_SWITCH}: true` },
        { id: "manifest", label: "Any other Deployment", codeLabel: "Deployment",
          code: `# spec.template.spec.containers[] › the app's container\n${envBlock(language)}\n\n${LABEL_BLOCK}` },
      ] },
  ];
}

/** Said once under the steps: only some namespaces need it. */
export const NETWORK_NOTE = `Allow TCP ${INTAKE_PORT} to the node's IP; traces go to the node the pod runs on and nowhere else.`;

/** What the team can check after the rollout, and how to undo it. */
export const AFTER_ROLLOUT = [
  "Open the service's Traces tab: a new trace has many spans (middleware, handlers, database and HTTP calls) instead of one.",
  "Error Inbox names the exception and the line that threw it.",
  "Requests, errors, latency and the Service Topology carry on under the same service name, taken from the pod.",
];

export const ROLLBACK = `Set ${HELM_SWITCH}: false (or remove the env and the label), then roll out again: the node agent goes back to tracing the pod by itself, even while the image still has the tracer. Remove the image change at leisure.`;
