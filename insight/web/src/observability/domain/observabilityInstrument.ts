// APM › Add Tracing: how an application team adds OpenTelemetry to a service
// so its traces carry framework spans (middleware, handlers, outgoing calls)
// and exceptions with stack traces. The node agent already takes OTLP from
// applications on its node (HTTP 34318, protobuf) and stops its own eBPF
// spans for a pod labelled as SDK-instrumented, so nothing is counted twice.
// docs/APM_SDK_PILOT_PLAN.md has the reasoning.

export type InstrumentLanguage = "node" | "java" | "python" | "dotnet" | "go" | "php" | "ruby" | "deno" | "elixir" | "rust" | "cpp";

export const LANGUAGES: ReadonlyArray<readonly [InstrumentLanguage, string]> = [["node", "Node.js"], ["java", "Java"], ["python", "Python"], ["dotnet", ".NET"], ["go", "Go"],
  ["php", "PHP"], ["ruby", "Ruby"], ["deno", "Deno"], ["elixir", "Elixir"], ["rust", "Rust"], ["cpp", "C++"]];

/** Languages with no zero-code tracer: the app's own code starts OpenTelemetry. */
const CODE_CHANGE: ReadonlySet<InstrumentLanguage> = new Set(["elixir", "rust", "cpp"]);
export const changesCode = (language: InstrumentLanguage): boolean => CODE_CHANGE.has(language);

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
  const own: Partial<Record<InstrumentLanguage, string[]>> = {
    node: ["- name: OTEL_NODE_DISABLED_INSTRUMENTATIONS", "  value: fs,dns,net"],
    python: ["- name: OTEL_PYTHON_LOGGING_AUTO_INSTRUMENTATION_ENABLED", "  value: \"false\""],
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
      ...(own[language] ?? []),
    ].map((line) => `  ${line}`),
  ].join("\n");
}

const LABEL_BLOCK = ["# Deployment › spec.template.metadata", "labels:", `  ${SDK_LABEL}: sdk`].join("\n");

const NODE_REGISTER = "@opentelemetry/auto-instrumentations-node/register";
/** Pinned, so every pipeline run builds the same tracer. */
export const NODE_PACKAGES = "@opentelemetry/api@1.10.0 @opentelemetry/auto-instrumentations-node@0.83.0";

/** OpenTelemetry's compile-time tool for Go, pinned. A Go program is compiled,
 *  so its tracer goes in while the image builds, not when the pod starts. */
export const GO_TOOL = "go.opentelemetry.io/otelc/tool/cmd/otelc@v1.3.0";

/** OpenTelemetry's PHP Distro: the extension and its instrumentations in one image. */
export const PHP_DISTRO = "ghcr.io/open-telemetry/opentelemetry-php-distro:0.9.2";
export const RUBY_GEM_VERSION = "0.1.1";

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
  go: [
    { title: "Build it with otelc", text: "Two lines in the build stage, nothing in the code or go.mod. otelc is OpenTelemetry's own build tool: it adds tracing for the libraries the app already uses (net/http, Gin, Echo v4, Fiber v2, gRPC, database/sql, pgx, go-redis, Kafka and more) while it compiles. Put it in front of the go build that is there today and keep that command's own flags. It needs Go 1.26 or newer.",
      code: `# build stage, before the existing go build
RUN go install ${GO_TOOL}

# the existing go build, with otelc in front
RUN CGO_ENABLED=0 otelc go build -trimpath -ldflags="-s -w" -o /out/service .`, codeLabel: "Dockerfile" },
  ],
  php: [
    { title: "Add the extension to the image", text: "Two COPY lines in the last stage, nothing in Composer or the code. OpenTelemetry's PHP Distro traces Laravel, Slim, PDO, MySQLi, PostgreSQL and cURL. It needs PHP 8.2 or newer. On an Alpine image, add -musl to the tag in both lines.",
      code: `COPY --from=${PHP_DISTRO} /opt/opentelemetry /opt/opentelemetry
COPY --from=${PHP_DISTRO} \\
    /opt/opentelemetry/php/distro/etc/opentelemetry-distro.ini \\
    /usr/local/etc/php/conf.d/98-opentelemetry-distro.ini`, codeLabel: "Dockerfile" },
  ],
  ruby: [
    { title: "Add the gem to the image", text: "In the last stage, before any USER line; nothing in the Gemfile or the code. It traces Rails, Sinatra, Rack, Faraday, Net::HTTP, Active Record, pg, mysql2, Redis, Sidekiq and more. It needs Ruby 3.3 or newer.",
      code: `RUN gem install --install-dir /otel --no-document opentelemetry-auto-instrumentation -v ${RUBY_GEM_VERSION}
ENV OTEL_RUBY_ADDITIONAL_GEM_PATH=/otel \\
    RUBYOPT="-r /otel/gems/opentelemetry-auto-instrumentation-${RUBY_GEM_VERSION}/lib/opentelemetry-auto-instrumentation.rb"
# Sinatra, Rack and other apps without Rails also need:
ENV OTEL_RUBY_REQUIRE_BUNDLER=true`, codeLabel: "Dockerfile" },
  ],
  deno: [
    { title: "Turn on Deno's own tracing", text: "OpenTelemetry is built into Deno 2.4 and newer, so there is nothing to install. It traces Deno.serve and fetch. The second setting keeps console output in the pod's log instead of sending it as OpenTelemetry logs.",
      code: "ENV OTEL_DENO=true OTEL_DENO_CONSOLE=ignore", codeLabel: "Dockerfile" },
  ],
  elixir: [
    { title: "Add the packages", text: "For Phoenix on Bandit. On Cowboy, use opentelemetry_cowboy instead of opentelemetry_bandit. The releases entry starts the exporter before the app and keeps the app running if tracing stops.",
      code: `# deps
{:opentelemetry_exporter, "~> 1.11"},
{:opentelemetry, "~> 1.7"},
{:opentelemetry_api, "~> 1.5"},
{:opentelemetry_bandit, "~> 0.3"},
{:opentelemetry_phoenix, "~> 2.0"},

# project › releases
my_app: [applications: [opentelemetry_exporter: :permanent, opentelemetry: :temporary]]`, codeLabel: "mix.exs" },
    { title: "Start it with the app", text: "Before the supervisor starts. The endpoint needs Plug.Telemetry, which Phoenix's own template already has.",
      code: `def start(_type, _args) do
  OpentelemetryBandit.setup()
  OpentelemetryPhoenix.setup(adapter: :bandit)

  # ...what is there today
end`, codeLabel: "application.ex" },
  ],
  rust: [
    { title: "Add the crates", text: "For Axum, or another server built on Tower. Keep the opentelemetry crates on the same version.",
      code: "cargo add opentelemetry@0.33 opentelemetry_sdk@0.33 opentelemetry-otlp@0.33\ncargo add opentelemetry-instrumentation-tower@0.19 --features axum", codeLabel: "Terminal" },
    { title: "Start it in main", text: "Add the layer after the routes, so spans are named by route. The last line sends what is left when the app stops.",
      code: `use opentelemetry::global;
use opentelemetry_instrumentation_tower::http::server::Layer;
use opentelemetry_otlp::SpanExporter;
use opentelemetry_sdk::{propagation::TraceContextPropagator, trace::SdkTracerProvider};

fn start_tracing() -> Result<SdkTracerProvider, Box<dyn std::error::Error>> {
    let exporter = SpanExporter::builder().with_http().build()?;
    let provider = SdkTracerProvider::builder().with_batch_exporter(exporter).build();
    global::set_text_map_propagator(TraceContextPropagator::new());
    global::set_tracer_provider(provider.clone());
    Ok(provider)
}

// in main
let tracing = start_tracing()?;
let app = Router::new()
    .route("/users/{id}", get(user)) // the existing routes
    .layer(Layer::new());
// ...serve the app, then
tracing.shutdown()?;`, codeLabel: "main.rs" },
  ],
  cpp: [
    { title: "Add the SDK to the build", text: "Debian 13 has it as a package. For another image, use vcpkg or Conan: the package there is opentelemetry-cpp, with OTLP over HTTP turned on.",
      code: `# Dockerfile, build stage
RUN apt-get update && apt-get install -y opentelemetry-cpp-dev \\
    libabsl-dev libprotobuf-dev protobuf-compiler libgrpc++-dev protobuf-compiler-grpc \\
    libcurl4-openssl-dev nlohmann-json3-dev
# Dockerfile, last stage
RUN apt-get update && apt-get install -y opentelemetry-cpp

# CMakeLists.txt
find_package(opentelemetry-cpp CONFIG REQUIRED)
target_link_libraries(app PRIVATE opentelemetry-cpp::otlp_http_exporter opentelemetry-cpp::trace)`, codeLabel: "Dockerfile and CMakeLists.txt" },
    { title: "Start it, then add spans", text: "C++ has no automatic tracing, so a trace holds only the spans the code starts: one for each request, and one for each step worth timing.",
      code: `#include <opentelemetry/exporters/otlp/otlp_http_exporter_factory.h>
#include <opentelemetry/sdk/trace/batch_span_processor_factory.h>
#include <opentelemetry/sdk/trace/batch_span_processor_options.h>
#include <opentelemetry/sdk/trace/tracer_provider_factory.h>
#include <opentelemetry/trace/provider.h>

namespace otlp = opentelemetry::exporter::otlp;
namespace sdktrace = opentelemetry::sdk::trace;
namespace trace_api = opentelemetry::trace;

// once, at the start of main; call Shutdown() on the result before exit
std::shared_ptr<sdktrace::TracerProvider> StartTracing() {
  auto processor = sdktrace::BatchSpanProcessorFactory::Create(
      otlp::OtlpHttpExporterFactory::Create(), sdktrace::BatchSpanProcessorOptions{});
  std::shared_ptr<sdktrace::TracerProvider> provider =
      sdktrace::TracerProviderFactory::Create(std::move(processor));
  trace_api::Provider::SetTracerProvider(std::shared_ptr<trace_api::TracerProvider>(provider));
  return provider;
}

// in each request handler
trace_api::StartSpanOptions options;
options.kind = trace_api::SpanKind::kServer;
auto span = trace_api::Provider::GetTracerProvider()->GetTracer("app")->StartSpan(
    "GET /users/{id}", {{"http.request.method", "GET"}, {"http.route", "/users/{id}"}}, options);
trace_api::Scope scope(span); // spans started below belong to this request
// ...handle the request
span->SetAttribute("http.response.status_code", 200);`, codeLabel: "C++" },
  ],
};

const OWN_SDK_NOTE: InstrumentStep = { title: "The app already starts OpenTelemetry itself", text: "Leave the app and its image as they are and do only the Deployment step. Its exporter must read the OTEL_EXPORTER_OTLP_* variables." };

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
  go: [
    { title: "Show an error's message and line", text: "Go has no exceptions to catch, so a failed request is marked as an error without its cause. To see the cause, record the error where the app handles it. This is the only part that changes code.",
      code: `// go get go.opentelemetry.io/otel/trace
import "go.opentelemetry.io/otel/trace"

trace.SpanFromContext(ctx).RecordError(err, trace.WithStackTrace(true))`, codeLabel: "Go" },
    { title: "Spans of one request end up in separate traces", text: "Pass the request's context to every call it makes: http.NewRequestWithContext, db.QueryContext, and r.Context() in the handler." },
    { title: "The same versions in every build", text: "otelc picks its tracing packages at build time and can raise the version of a library the app shares with them, such as gRPC, in the built program. To fix the versions, run this once in the repository and commit the changes it makes.",
      code: `go install ${GO_TOOL}\notelc pin`, codeLabel: "Terminal" },
    OWN_SDK_NOTE,
    { title: "The build has no internet access", text: "otelc downloads Go modules while it builds. Point GOPROXY at a proxy the build can reach." },
  ],
  php: [
    { title: "PHP-FPM shows no traces", text: "PHP-FPM hides the pod's variables from PHP unless the pool allows them. The official php images already do; in another image, add this to the pool file.",
      code: "clear_env = no", codeLabel: "php-fpm pool" },
    { title: "The image is not an official php image", text: "Copy the .ini file to the folder php --ini shows as the one it scans." },
    { title: "The image is thread-safe (a -zts tag)", text: "The extension does nothing there. Use the normal image." },
    { title: "The app already uses Datadog, New Relic or another PHP tracer", text: "Remove its extension first; two in one process conflict." },
    { title: "The app uses Symfony", text: "The distro does not trace Symfony's own steps. Database and cURL calls still show." },
  ],
  ruby: [
    { title: "The Gemfile already has opentelemetry gems", text: "Remove them, with their setup code. The gem loads its own versions, and two sets conflict." },
    { title: "The Dockerfile already sets RUBYOPT", text: "Put both in one value; a second ENV replaces the first." },
    { title: "Ruby 4.0 and \"cannot load such file -- logger\"", text: "Add gem \"logger\" to the Gemfile; Ruby 4.0 no longer loads it by itself." },
    { title: "The app already uses Datadog", text: "Remove the datadog gem and its initializer, or the two tracers record the same calls." },
  ],
  deno: [
    { title: "Show an error's message and line", text: "Deno marks a failed request as an error without its cause. To see the cause, record the error where the app handles it.",
      code: `import { trace } from "npm:@opentelemetry/api@1";

trace.getActiveSpan()?.recordException(err);`, codeLabel: "TypeScript" },
  ],
  elixir: [
    { title: "Database queries", text: "Add opentelemetry_ecto to the deps and one line per repo, next to the other setup lines.",
      code: "OpentelemetryEcto.setup([:my_app, :repo])", codeLabel: "application.ex" },
    { title: "The log says \"client error exporting\"", text: "The app has the packages but tracing is off in the Deployment. Set OTEL_TRACES_EXPORTER to none there." },
    { title: "An Erlang app", text: "The same packages work from rebar3: add opentelemetry, opentelemetry_exporter and opentelemetry_cowboy, and call opentelemetry_cowboy:setup() when the app starts." },
    OWN_SDK_NOTE,
  ],
  rust: [
    { title: "Show an error's message", text: "Record it where the handler turns it into a response.",
      code: `use opentelemetry::{trace::{Status, TraceContextExt}, Context};

let cx = Context::current();
cx.span().record_error(&err);
cx.span().set_status(Status::error(err.to_string()));`, codeLabel: "Rust" },
    { title: "The app uses Actix Web", text: "Use opentelemetry-instrumentation-actix-web instead of the Tower crate. The rest of the setup is the same." },
    OWN_SDK_NOTE,
  ],
  cpp: [
    { title: "Show an error's message", text: "Record it on the request's span.",
      code: `span->AddEvent("exception", {{"exception.type", "std::runtime_error"}, {"exception.message", e.what()}});
span->SetStatus(trace_api::StatusCode::kError, e.what());`, codeLabel: "C++" },
    { title: "Requests from another traced service start a new trace", text: "The example does not read the caller's trace. To join it, read the traceparent header with the SDK's HttpTraceContext propagator and pass the result as options.parent." },
    { title: "Databases and caches", text: "Leave PostgreSQL, Redis and other ready-made servers as they are; this is for your own C++ services." },
    OWN_SDK_NOTE,
  ],
};

/** The card above the steps: what the app gains and what has to change. */
export function introText(language: InstrumentLanguage): string {
  if (language === "cpp") return "Every service is already traced from outside, and for C++ that is often enough. Add OpenTelemetry when you need to see the steps inside a request. This changes the app's code, its image and its Deployment. The service keeps its name.";
  const seen = NO_ERROR_LINE.has(language) ? "" : ", and errors with the line that threw them";
  const change = changesCode(language)
    ? "This language has no tracer that works without code, so the app's code changes a little, then its Deployment. The service keeps its name."
    : "One image change and one Deployment change, no code change. The service keeps its name; there is nothing to fill in.";
  return `Every service is already traced from outside. Adding OpenTelemetry to the app also shows what happens inside a request: handlers, database and HTTP calls with their timing${seen}. ${change}`;
}

/** Languages whose errors carry a message and line only where the app records them. */
const NO_ERROR_LINE: ReadonlySet<InstrumentLanguage> = new Set(["go", "deno", "rust", "cpp"]);

/** The closed notes' heading: when a team needs to open them. */
export function notesTitle(language: InstrumentLanguage): string {
  if (language === "go") return "Only for error details, fixed versions, or an app that already uses OpenTelemetry";
  if (NO_ERROR_LINE.has(language) || language === "elixir") return "Only for error details, database calls, or an unusual setup";
  if (language === "php" || language === "ruby") return "Only if the app already has a tracer, or its image is unusual";
  return "Only if the app already uses Datadog or Sentry, or its Dockerfile is unusual";
}

/** Every step for one language, in order: the image, then the Deployment. */
export function instrumentSteps(language: InstrumentLanguage): InstrumentStep[] {
  return [
    ...LANGUAGE_STEPS[language],
    { title: "Turn it on in the Deployment", text: "In the same release as the change above, not before: it also tells the node agent to stop its own traces for the pod, so turned on without the tracer the service has no traces at all.",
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
export function afterRollout(language: InstrumentLanguage): string[] {
  const spans: Partial<Record<InstrumentLanguage, string>> = {
    go: "a span for each database, HTTP and gRPC call inside the request instead of one span",
    deno: "a span for the request and one for each fetch it makes",
    elixir: "a span for the request, named by its route",
    rust: "a span for the request, named by its route",
    cpp: "the spans the code starts",
  };
  const errors = NO_ERROR_LINE.has(language)
    ? "Failed requests are marked as errors. Error Inbox names the error only where the app records it (see the notes above)."
    : language === "php" ? "Error Inbox names the exception and its line for Laravel and Slim apps."
    : "Error Inbox names the exception and the line that threw it.";
  return [
    `Open the service's Traces tab: a new trace has ${spans[language] ?? "many spans (middleware, handlers, database and HTTP calls) instead of one"}.`,
    errors,
    "Requests, errors, latency and the Service Topology carry on under the same service name, taken from the pod.",
  ];
}

export const ROLLBACK = `Set ${HELM_SWITCH}: false (or remove the env and the label), then roll out again: the node agent goes back to tracing the pod by itself, even while the app still has the tracer. Remove the other changes at leisure.`;
