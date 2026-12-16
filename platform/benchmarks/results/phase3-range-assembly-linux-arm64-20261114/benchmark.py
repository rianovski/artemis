import json
import math
import struct
import time
from urllib.parse import urlencode

from tsdb_e2e import http, wait, write_series

BACKENDS = {
    "baseline": ("http://baseline:9009", "c" * 43, "e" * 43),
    "artemis": ("http://metrics:9009", "c" * 43, "e" * 43),
    "prometheus": ("http://prometheus:9090", None, None),
}
JOBS = 16
INSTANCES = 12
STEPS = 120
EXPRESSION = "bench_join_used / on(job) group_left(zone) bench_join_capacity"


def points(value):
    return [(step, struct.unpack("<Q", struct.pack("<d", value + step))[0])
            for step in range(STEPS)]


anchor = int(time.time()) - STEPS - 5
wait(lambda: http(BACKENDS["prometheus"][0] + "/-/ready")[0] == 200, "Prometheus readiness")
for base, writer, _ in BACKENDS.values():
    for job in range(JOBS):
        labels = {"job": str(job)}
        write_series(base + "/api/v1/write", anchor,
                     {"__name__": "bench_join_capacity", "zone": "local", **labels},
                     points(256), writer)
        for instance in range(INSTANCES):
            write_series(base + "/api/v1/write", anchor,
                         {"__name__": "bench_join_used", "instance": str(instance), **labels},
                         points(instance + 1), writer)


def verify(data):
    assert data["resultType"] == "matrix"
    series_seen = set()
    for series in data["result"]:
        labels = series["metric"]
        assert set(labels) == {"job", "instance", "zone"} and labels["zone"] == "local", labels
        job, instance = int(labels["job"]), int(labels["instance"])
        assert 0 <= job < JOBS and 0 <= instance < INSTANCES
        assert (job, instance) not in series_seen
        series_seen.add((job, instance))
        assert len(series["values"]) == STEPS
        for step, (timestamp, value) in enumerate(series["values"]):
            assert timestamp == anchor + step
            assert math.isclose(float(value), (instance + 1 + step) / (256 + step), rel_tol=1e-12)
    assert len(series_seen) == JOBS * INSTANCES


route = "/api/v1/query_range?" + urlencode(
    {"query": EXPRESSION, "start": anchor, "end": anchor + STEPS - 1, "step": 1}
)
latency = {name: [] for name in BACKENDS}
for run in range(35):
    for name in list(BACKENDS)[::1 if run % 2 == 0 else -1]:
        base, _, reader = BACKENDS[name]
        start = time.perf_counter_ns()
        status, response = http(base + route, reader)
        delta = time.perf_counter_ns() - start
        assert status == 200, (status, response)
        verify(response["data"])
        if run >= 5:
            latency[name].append(delta)
print(json.dumps({
    "expression": EXPRESSION, "input_points": JOBS * (INSTANCES + 1) * STEPS,
    "output_points": JOBS * INSTANCES * STEPS, "workload": "HTTP incl. JSON decode, cache disabled",
    "results": {name: {"p50_ms": sorted(values)[14] / 1e6, "p95_ms": sorted(values)[28] / 1e6,
                       "latency_ns": values} for name, values in latency.items()},
}, indent=2))
