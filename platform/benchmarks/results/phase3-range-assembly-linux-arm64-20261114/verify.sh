#!/bin/bash
set -euo pipefail
compose=(docker compose -p artemis-promql-range-assembly -f deploy/compose/tsdb-test.yaml -f artifacts/promql-range-assembly/runtime.yaml)
trap '"${compose[@]}" down --volumes > artifacts/promql-range-assembly/cleanup.log 2>&1' EXIT
"${compose[@]}" up -d --no-build --pull never fixture metrics gateway prometheus grafana baseline
"${compose[@]}" run --rm --no-deps test
"${compose[@]}" stop grafana gateway fixture
"${compose[@]}" run --rm --no-deps -e PYTHONPATH=/workspace/tests/compatibility -v "$PWD/artifacts/promql-range-assembly/benchmark.py:/tmp/benchmark.py:ro" test /opt/test-venv/bin/python /tmp/benchmark.py > artifacts/promql-range-assembly/benchmark.json
