import assert from "node:assert/strict";
import { imageShort, imageTech } from "./imageTech.ts";

assert.deepEqual(imageTech("solr:9.4"), { key: "solr", label: "Solr" });
assert.equal(imageTech("docker.io/bitnami/postgresql:16")?.key, "postgresql");
assert.equal(imageTech("ghcr.io/nginxinc/nginx-gateway-fabric:1.2")?.key, "nginx", "nginx before the gateway rule");
assert.equal(imageTech("temporalio/server:1.24")?.key, "temporal");
assert.equal(imageTech("eclipse-temurin:21-jre")?.key, "java");
assert.equal(imageTech("node:20-alpine")?.key, "node", "node wins over its alpine tag");
assert.equal(imageTech("123456789.dkr.ecr.ap-southeast-1.amazonaws.com/be-cms:prod-1613158"), null, "an app's own image says nothing");
assert.equal(imageTech("registry.local:5000/redis:7")?.key, "redis", "registry with a port is dropped");
assert.equal(imageShort("123456789.dkr.ecr.ap-southeast-1.amazonaws.com/be-cms:prod-1613158"), "be-cms:prod-1613158");
assert.equal(imageShort("solr@sha256:abc"), "solr");
assert.equal(imageShort("temporalio/server:1.24"), "temporalio/server:1.24", "the org stays: server alone says nothing");
assert.equal(imageShort("ghcr.io/nginxinc/nginx-gateway-fabric:1.2"), "nginxinc/nginx-gateway-fabric:1.2");

import { podTech, techCounts } from "./imageTech.ts";
assert.equal(podTech(["demo-app/be-cms:1", "envoyproxy/envoy:v1"]), "own", "a sidecar does not name the app's pod");
assert.equal(podTech(["envoyproxy/envoy:v1"]), "envoy", "a proxy on its own is a proxy");
assert.equal(podTech(["envoyproxy/envoy:v1", "solr:9"]), "solr");
assert.equal(podTech(["demo-app/be-cms:1"]), "own");
assert.equal(podTech(undefined), "none");
assert.deepEqual(techCounts([{ images: ["solr:9"] }, { images: ["demo-app/a:1"] }, { images: ["solr:9"] }, { images: ["nginx:1"] }, {}]).map((t) => `${t.key}:${t.count}`),
  ["solr:2", "nginx:1", "own:1", "none:1"]);

import { processTech } from "./imageTech.ts";
assert.equal(processTech("java")?.key, "java");
assert.equal(processTech("python3.11")?.key, "python");
assert.equal(processTech("containerd-shim")?.key, "container");
assert.equal(processTech("kubelet")?.key, "kubernetes");
assert.equal(processTech("temporal-server")?.key, "temporal");
assert.equal(processTech("javascript"), null, "a name only like java is not java");

import { processTechCounts } from "./imageTech.ts";
assert.deepEqual(processTechCounts([{ name: "java" }, { name: "sshd" }, { name: "containerd" }, { name: "java" }, { name: "systemd" }, { name: "systemd" }, { name: "systemd" }]).map((t) => `${t.key}:${t.count}`),
  ["java:2", "container:1", "other:4"], "other last even when largest");
