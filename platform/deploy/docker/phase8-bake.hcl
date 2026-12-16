group "default" {
  targets = ["agent", "gateway", "metrics", "traces", "logs", "profiles", "operations-test"]
}

target "base" {
  context    = "."
  dockerfile = "deploy/docker/Dockerfile"
}

target "agent" {
  inherits = ["base"]
  target   = "runtime"
  tags     = ["artemis-agent:phase8"]
}

target "gateway" {
  inherits = ["base"]
  target   = "gateway-runtime"
  tags     = ["artemis-gateway:phase8"]
}

target "metrics" {
  inherits = ["base"]
  target   = "metrics-runtime"
  tags     = ["artemis-metrics:phase8"]
}

target "traces" {
  inherits = ["base"]
  target   = "traces-runtime"
  tags     = ["artemis-traces:phase8"]
}

target "logs" {
  inherits = ["base"]
  target   = "logs-runtime"
  tags     = ["artemis-logs:phase8"]
}

target "profiles" {
  inherits = ["base"]
  target   = "profiles-runtime"
  tags     = ["artemis-profiles:phase8"]
}

target "operations-test" {
  inherits = ["base"]
  target   = "operations-test"
  tags     = ["artemis-operations-test:phase8"]
}
