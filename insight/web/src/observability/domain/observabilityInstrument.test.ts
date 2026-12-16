import assert from "node:assert/strict";
import { HELM_SWITCH, LANGUAGES, LANGUAGE_NOTES, SDK_LABEL, envBlock, instrumentSteps } from "./observabilityInstrument.ts";

const env = envBlock("node");
assert.ok(env.indexOf("HOST_IP") < env.indexOf("$(HOST_IP)"), "HOST_IP is declared before the endpoint uses it");
assert.match(env, /value: http:\/\/\$\(HOST_IP\):34318/);
assert.match(env, /value: http\/protobuf/);
assert.doesNotMatch(env, /OTEL_SERVICE_NAME/, "the node agent names traces after the pod; nothing to fill in");
assert.match(env, /OTEL_NODE_DISABLED_INSTRUMENTATIONS/);
assert.doesNotMatch(envBlock("java"), /OTEL_NODE/);

for (const [lang] of LANGUAGES) {
  const steps = instrumentSteps(lang);
  assert.ok(steps.length >= 2 && steps.length <= 3, lang);
  const deploy = steps.find((s) => s.variants)?.variants ?? [];
  assert.equal(deploy[0]?.id, "helm", `${lang} leads with the Helm switch`);
  assert.equal(deploy[0]?.code.split("\n").filter((l) => !l.startsWith("#")).join(""), `${HELM_SWITCH}: true`, `${lang}: one line in Helm`);
  assert.ok(deploy[1]?.code.includes(`${SDK_LABEL}: sdk`) && deploy[1].code.includes("status.hostIP"), `${lang} manifest has env and label`);
  assert.ok(steps.some((s) => s.codeLabel === "Dockerfile"), `${lang} changes the image`);
  assert.ok(!steps.some((s) => s.code?.includes("OTEL_SERVICE_NAME")), `${lang} asks for no service name`);
  assert.ok(new Set(steps.map((s) => s.title)).size === steps.length, `${lang} step titles are unique`);
}
const node = instrumentSteps("node").map((s) => s.code).join("\n");
assert.match(node, /ENV NODE_OPTIONS="--require @opentelemetry\/auto-instrumentations-node\/register"/);
assert.match(node, /RUN npm install --no-save @opentelemetry\/api@\d+\.\d+\.\d+ @opentelemetry\/auto-instrumentations-node@\d+\.\d+\.\d+/, "pinned, in the image");
assert.equal(instrumentSteps("node").filter((s) => s.codeLabel === "Dockerfile").length, 1, "one Dockerfile step, no package.json step");
assert.doesNotMatch(node, /package\.json\b(?! or the code)/);
assert.doesNotMatch(node, /Sentry|dd-trace/, "the steps stay plain; tracer conflicts are notes");
assert.match(LANGUAGE_NOTES.node.map((n) => n.code ?? "").join("\n"), /openTelemetrySpanProcessors/, "the Sentry route is a note");
assert.match(instrumentSteps("java").map((s) => s.code).join("\n"), /JAVA_TOOL_OPTIONS="-javaagent:\/otel\/opentelemetry-javaagent.jar"/);
assert.match(instrumentSteps("python").map((s) => s.code).join("\n"), /opentelemetry-instrument/);
console.log("Observability instrument test: PASS");
