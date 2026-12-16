#!/usr/bin/env python3
"""Exercise genuine Go pprof files with Artemis, Pyroscope and Grafana."""

import argparse
import base64
import gzip
import json
import os
from pathlib import Path
import time
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode
from urllib.request import Request, urlopen

ARTEMIS = os.environ.get("ARTEMIS_PROFILES_URL", "http://profiles:9015")
PYROSCOPE = "http://pyroscope:4040"
GRAFANA = "http://grafana:3000"
WRITE_ALPHA = "a" * 43
READ_ALPHA = "b" * 43
BETA = "c" * 43
CPU = "process_cpu:cpu:nanoseconds:cpu:nanoseconds"
GOROUTINE = "goroutine:goroutine:count:goroutine:count"
THREADCREATE = "threadcreate:threadcreate:count:threadcreate:count"
PUSH = "/push.v1.PusherService/Push"
QUERIER = "/querier.v1.QuerierService/"
NATIVE = "/api/v1/profiles"


def request(base, path, token=None, payload=None, headers=None):
    headers = dict(headers or {})
    if token:
        headers["Authorization"] = "Bearer " + token
    if isinstance(payload, (dict, list)):
        payload = json.dumps(payload).encode()
        headers["Content-Type"] = "application/json"
    try:
        with urlopen(Request(base + path, data=payload, headers=headers), timeout=10) as response:
            return response.status, response.read()
    except HTTPError as error:
        return error.code, error.read()


def checked(result):
    status, body = result
    assert status == 200, (status, body[:2000])
    return json.loads(body)


def wait(predicate, label, seconds=40):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            if result := predicate():
                return result
        except (URLError, TimeoutError):
            pass
        time.sleep(0.2)
    raise AssertionError(label + " timed out")


def labels(service, kind, variant):
    result = [{"name": "__name__", "value": kind}, {"name": "service_name", "value": service},
              {"name": "variant", "value": variant}]
    if kind == "memory":
        # Read the incoming allocation values without cumulative-to-delta conversion.
        result.append({"name": "__delta__", "value": "false"})
    return result


def series(service, kind, variant, *pprofs):
    return {"labels": labels(service, kind, variant),
            "samples": [{"rawProfile": base64.b64encode(body).decode()} for body in pprofs]}


def rpc(base, method, payload, token=None):
    return checked(request(base, QUERIER + method, token, payload,
                           {"Connect-Protocol-Version": "1"}))


def protobuf_field(tag, payload):
    length = len(payload)
    output = bytearray([tag << 3 | 2])
    while length >= 128:
        output.append((length & 127) | 128)
        length >>= 7
    output.append(length)
    return bytes(output) + payload


def push_proto(tenant, service, kind, variant, profile):
    def pair(label):
        return protobuf_field(1, label["name"].encode()) + protobuf_field(2, label["value"].encode())
    series_bytes = b"".join(protobuf_field(1, pair(label)) for label in labels(service, kind, variant))
    series_bytes += protobuf_field(2, protobuf_field(1, profile))
    body = gzip.compress(protobuf_field(1, series_bytes))
    status, response = request(ARTEMIS, PUSH, tenant, body, {
        "Content-Type": "application/proto", "Content-Encoding": "gzip",
        "Connect-Protocol-Version": "1",
    })
    assert (status, response) == (200, b""), (status, response)


def upload(profile, kind, variant):
    params = urlencode({"name": kind, "service_name": "checkout", "label.variant": variant})
    return checked(request(ARTEMIS, NATIVE + "?" + params, WRITE_ALPHA, profile,
                           {"Content-Type": "application/octet-stream"}))


def native(fixtures):
    profiles = {path.stem.split(".")[0]: path.read_bytes() for path in fixtures.glob("*.pb.gz")}
    assert set(profiles) == {"baseline", "comparison", "heap", "goroutine", "goroutine_growth", "threadcreate"}, profiles.keys()
    start_ns = time.time_ns() - 3600_000_000_000
    end_ns = time.time_ns() + 10_000_000_000
    start, end = start_ns // 1_000_000, end_ns // 1_000_000
    path = NATIVE + "?" + urlencode({"start_ns": start_ns, "end_ns": end_ns})
    batch = {"series": [series("checkout", "process_cpu", "baseline", profiles["baseline"]),
                        series("checkout", "memory", "heap", profiles["heap"])]}
    assert request(ARTEMIS, PUSH, READ_ALPHA, batch)[0] == 403
    assert request(ARTEMIS, PUSH, WRITE_ALPHA, batch, {"X-Scope-OrgID": "beta"})[0] == 403
    assert checked(request(ARTEMIS, PUSH, WRITE_ALPHA, batch)) == {}
    assert upload(profiles["baseline"], "process_cpu", "baseline") == {"inserted": 0}
    assert upload(profiles["comparison"], "process_cpu", "comparison") == {"inserted": 1}
    for kind in ("goroutine", "threadcreate"):
        assert upload(profiles[kind], kind, kind) == {"inserted": 1}
        assert upload(profiles[kind], kind, kind) == {"inserted": 0}
    push_proto(WRITE_ALPHA, "checkout", "goroutine", "goroutine_growth", profiles["goroutine_growth"])
    push_proto(BETA, "payments", "process_cpu", "comparison", profiles["comparison"])
    bad = {"series": [series("atomic", "process_cpu", "invalid", profiles["baseline"], b"invalid")]}
    assert request(ARTEMIS, PUSH, WRITE_ALPHA, bad)[0] == 400
    assert request(ARTEMIS, path)[0] == 401
    assert request(ARTEMIS, path, WRITE_ALPHA)[0] == 403
    rows = checked(request(ARTEMIS, path, READ_ALPHA))["profiles"]
    assert len(rows) == len(profiles), rows
    by_variant = {}
    for row in rows:
        variant = {label["name"]: label["value"] for label in row["labels"]}["variant"]
        by_variant[variant] = row
        url = NATIVE + "/" + row["id"]
        status, body = request(ARTEMIS, url, READ_ALPHA)
        assert status == 200 and gzip.decompress(body) == gzip.decompress(profiles[variant])
        assert request(ARTEMIS, url, BETA)[0] == 404
        timestamp = int(row["time_nanos"])
        exact = NATIVE + "?" + urlencode({"start_ns": timestamp, "end_ns": timestamp + 1})
        assert {p["id"] for p in checked(request(ARTEMIS, exact, READ_ALPHA))["profiles"]} == {
            p["id"] for p in rows if int(p["time_nanos"]) == timestamp
        }
    heap_kind = next(kind["ID"] for kind in by_variant["heap"]["types"] if kind["sampleType"] == "inuse_space")
    heap_alloc = next(kind["ID"] for kind in by_variant["heap"]["types"] if kind["sampleType"] == "alloc_space")

    def selection(kind, variant):
        return {"startNs": str(start_ns), "endNs": str(end_ns), "profileTypeID": kind,
                "labelSelector": '{service_name="checkout",variant="' + variant + '"}'}

    def aggregate(kind, variant):
        return checked(request(ARTEMIS, NATIVE + "/query", READ_ALPHA, selection(kind, variant)))

    baseline = aggregate(CPU, "baseline")
    comparison = aggregate(CPU, "comparison")
    heap = aggregate(heap_kind, "heap")
    alloc = aggregate(heap_alloc, "heap")
    goroutine = aggregate(GOROUTINE, "goroutine")
    threadcreate = aggregate(THREADCREATE, "threadcreate")
    cases = [(baseline, "main.cpuBaseline"), (comparison, "main.cpuComparison"),
             (heap, "main.heapFixture"), (alloc, "main.heapFixture")]
    cases.append((goroutine, "main.goroutineFixture"))
    for result, function in cases:
        assert result["profiles"] == 1 and int(result["total"]) > 0, result
        assert function in {frame.get("name") for stack in result["stacks"] for frame in stack["frames"]}
    goroutine_workers = sum(int(stack["value"]) for stack in goroutine["stacks"]
                            if any(frame.get("name") == "main.goroutineFixture" for frame in stack["frames"]))
    assert goroutine_workers == 8, goroutine
    growth = checked(request(ARTEMIS, NATIVE + "/compare", READ_ALPHA, {
        "baseline": selection(GOROUTINE, "goroutine"), "comparison": selection(GOROUTINE, "goroutine_growth"),
    }))
    assert sum(int(stack["delta"]) for stack in growth["stacks"]
               if any(frame.get("name") == "main.goroutineFixture" for frame in stack["frames"])) == 4, growth
    assert threadcreate["profiles"] == 1 and int(threadcreate["total"]) > 0, threadcreate
    assert sum(int(stack["value"]) for stack in threadcreate["stacks"]) == int(threadcreate["total"])
    difference = checked(request(ARTEMIS, NATIVE + "/compare", READ_ALPHA, {
        "baseline": selection(CPU, "baseline"), "comparison": selection(CPU, "comparison"),
    }))
    assert difference["baselineTotal"] == baseline["total"]
    assert difference["comparisonTotal"] == comparison["total"]
    assert sum(int(row["delta"]) for row in difference["stacks"]) == int(difference["delta"])
    assert any(int(row["delta"]) < 0 for row in difference["stacks"])
    assert any(int(row["delta"]) > 0 for row in difference["stacks"])
    values = rpc(ARTEMIS, "LabelValues", {"name": "service_name", "start": start, "end": end}, READ_ALPHA)
    assert values == {"names": ["checkout"]}, values
    kinds = rpc(ARTEMIS, "ProfileTypes", {"start": str(start), "end": str(end)}, READ_ALPHA)
    assert {CPU, heap_kind, heap_alloc, GOROUTINE, THREADCREATE} <= {kind["ID"] for kind in kinds["profileTypes"]}
    beta = rpc(ARTEMIS, "ProfileTypes", {"start": str(start), "end": str(end)}, BETA)
    assert {kind["ID"] for kind in beta["profileTypes"]} == {kind["ID"] for kind in by_variant["comparison"]["types"]}
    return profiles, start, end, [(CPU, "baseline", "main.cpuBaseline", int(baseline["total"])),
                                  (CPU, "comparison", "main.cpuComparison", int(comparison["total"])),
                                  (heap_kind, "heap", "main.heapFixture", int(heap["total"])),
                                  (heap_alloc, "heap", "main.heapFixture", int(alloc["total"])),
                                  (GOROUTINE, "goroutine", "main.goroutineFixture", int(goroutine["total"])),
                                  (THREADCREATE, "threadcreate", None, int(threadcreate["total"]))]


def reference(profiles, start, end, cases):
    wait(lambda: request(PYROSCOPE, "/ready")[0] == 200, "Pyroscope ready")
    payload = {"series": [
        series("checkout", "process_cpu", "baseline", profiles["baseline"]),
        series("checkout", "process_cpu", "comparison", profiles["comparison"]),
        series("checkout", "memory", "heap", profiles["heap"]),
        series("checkout", "goroutine", "goroutine", profiles["goroutine"]),
        series("checkout", "threadcreate", "threadcreate", profiles["threadcreate"]),
    ]}
    assert checked(request(PYROSCOPE, PUSH, payload=payload,
                           headers={"Connect-Protocol-Version": "1"})) == {}

    def selection(kind, variant):
        return {"start": str(start), "end": str(end), "profileTypeID": kind,
                "labelSelector": '{service_name="checkout",variant="' + variant + '"}'}

    for kind, variant, symbol, total in cases:
        query = selection(kind, variant)
        def nonempty():
            graph = rpc(PYROSCOPE, "SelectMergeStacktraces", query).get("flamegraph", {})
            return graph if int(graph.get("total", 0)) > 0 else None
        try:
            expected = wait(nonempty, "Pyroscope " + variant, seconds=8)
        except AssertionError as error:
            kinds = rpc(PYROSCOPE, "ProfileTypes", {"start": start, "end": end})
            labels = rpc(PYROSCOPE, "LabelValues", {"name": "service_name", "start": start, "end": end})
            raise AssertionError((kind, variant, kinds, labels)) from error
        actual = rpc(ARTEMIS, "SelectMergeStacktraces", query, READ_ALPHA)["flamegraph"]
        assert int(actual["total"]) == int(expected["total"]) == total, (kind, actual, expected)
        if symbol is None:
            continue
        assert symbol in actual["names"] and symbol in expected["names"], (kind, symbol)
        # A goroutine parked in a channel has its waiting function above the leaf.
        value_offset = 1 if kind == GOROUTINE else 2
        def frame_sum(graph):
            index = graph["names"].index(symbol)
            return sum(int(level["values"][offset + value_offset]) for level in graph["levels"]
                       for offset in range(0, len(level["values"]), 4)
                       if int(level["values"][offset + 3]) == index)
        assert frame_sum(actual) == frame_sum(expected) > 0, (kind, symbol)
    diff = {"left": selection(CPU, "baseline"), "right": selection(CPU, "comparison")}
    for base, token in [(ARTEMIS, READ_ALPHA), (PYROSCOPE, None)]:
        graph = rpc(base, "Diff", diff, token)["flamegraph"]
        assert (int(graph["leftTicks"]), int(graph["rightTicks"])) == (cases[0][3], cases[1][3])
        assert all(len(level["values"]) % 7 == 0 for level in graph["levels"])
    return len(cases)


def grafana(path, payload=None):
    auth = base64.b64encode(b"validation:local-ephemeral-test-only").decode()
    return request(GRAFANA, path, payload=payload, headers={"Authorization": "Basic " + auth})


def grafana_frames(start, end, heap_kind):
    wait(lambda: grafana("/api/health")[0] == 200, "Grafana ready")
    data_source_type = "grafana-pyroscope-datasource"
    frames = 0
    for tenant, kind, selector, symbol, excluded in [
        ("alpha", CPU, '{service_name="checkout",variant="baseline"}', "main.cpuBaseline", "main.cpuComparison"),
        ("alpha", heap_kind, '{service_name="checkout"}', "main.heapFixture", "main.cpuComparison"),
        ("alpha", GOROUTINE, '{service_name="checkout",variant="goroutine"}', "main.goroutineFixture", "main.cpuComparison"),
        ("alpha", THREADCREATE, '{service_name="checkout"}', None, "main.cpuComparison"),
        ("beta", CPU, "{}", "main.cpuComparison", "main.cpuBaseline"),
    ]:
        uid = "artemis-profiles-" + tenant
        health = checked(grafana("/api/datasources/uid/" + uid + "/health"))
        assert health["status"] == "OK", health
        result = checked(grafana("/api/ds/query", {
            "from": str(start), "to": str(end),
            "queries": [{"refId": "A", "datasource": {"type": data_source_type, "uid": uid},
                         "profileTypeId": kind, "labelSelector": selector, "queryType": "both",
                         "intervalMs": 1000, "maxDataPoints": 512, "groupBy": ["service_name"]}],
        }))["results"]["A"]
        assert not result.get("error"), result
        graphs = [frame for frame in result["frames"]
                  if frame["schema"].get("meta", {}).get("preferredVisualisationType") == "flamegraph"]
        assert len(graphs) == 1, [frame["schema"] for frame in result["frames"]]
        graph = graphs[0]
        label_index = next(index for index, field in enumerate(graph["schema"]["fields"]) if field["name"] == "label")
        legend = graph["schema"]["fields"][label_index]["config"]["type"]["enum"]["text"]
        names = [legend[index] for index in graph["data"]["values"][label_index]]
        assert (symbol is None or symbol in names) and excluded not in names, (symbol, names)
        series = [frame for frame in result["frames"] if frame["schema"].get("name") == "series"]
        assert series and any(value > 0 for frame in series for value in frame["data"]["values"][1])
        frames += len(result["frames"])
    plugin = checked(grafana("/api/plugins/" + data_source_type + "/settings"))
    return frames, plugin["info"]["version"]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("fixtures", type=Path)
    parser.add_argument("--native-only", action="store_true")
    args = parser.parse_args()
    profiles, start, end, cases = native(args.fixtures)
    evidence = {"real_go_pprof": True, "native_range_diff_download": True,
                "connect_protobuf_push": True, "tenant_isolation": True,
                "verified_native_sample_types": len(cases)}
    if not args.native_only:
        evidence["pyroscope_reference_cases"] = reference(profiles, start, end, cases)
        evidence["grafana_frames"], evidence["grafana_plugin"] = grafana_frames(start, end, cases[2][0])
    print(json.dumps(evidence))


if __name__ == "__main__":
    main()
