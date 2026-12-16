"""Hub-shaped synthetic data, derived from the hub query corpus.

The metric names, label keys and label values come from the PromQL corpus
itself, so the corpus queries select real series instead of returning empty
results on both sides. Everything is deterministic: the same scale and end
time give byte-identical payloads, sent unchanged to the reference and to
Artemis.
"""
import collections
import hashlib
import json
import os
import re
import struct

HERE = os.path.dirname(os.path.abspath(__file__))
CORPUS = os.path.join(HERE, "..", "hub-corpus")

# Words in a PromQL expression that are not metric names.
KEYWORDS = set("""
sum avg max min count topk bottomk rate irate increase delta idelta histogram_quantile by without on
ignoring group_left group_right and or unless bool offset label_replace label_join clamp clamp_min
clamp_max time timestamp absent absent_over_time predict_linear deriv vector scalar abs ceil floor round
sort sort_desc sum_over_time avg_over_time max_over_time min_over_time count_over_time last_over_time
quantile_over_time stddev_over_time stdvar_over_time changes resets tlast_over_time tfirst_over_time
quantile count_values group exp ln log2 log10 sqrt day_of_week hour minute month year inf nan stdvar
stddev present_over_time sgn
""".split())
MATCHER = re.compile(r'([a-zA-Z_][a-zA-Z0-9_]*)\s*(=~|!~|!=|=)\s*"((?:[^"\\]|\\.)*)"')
SELECTOR = re.compile(r'(?<![\w:."])([a-zA-Z_:][a-zA-Z0-9_:]*)\s*(\{[^{}]*\})?')
GROUPING = re.compile(r'\b(?:by|without|on|ignoring|group_left|group_right)\s*\(([^)]*)\)')

# __name__, job and instance come on top, staying under VictoriaMetrics' 40.
MAX_LABELS = 30

SCALES = {
    # series per metric name, sample interval, hours of data
    "small": (4, 30, 2),
    "medium": (40, 30, 2),
}


def literal_values(op, value):
    """Concrete values a matcher accepts, for building series that match."""
    if op == "=":
        return [value]
    if op == "=~" and value and re.fullmatch(r"[\w.:/@ -]+(\|[\w.:/@ -]+)*", value):
        return value.split("|")
    return []


def strip_outside_braces(q):
    """Drop string literals outside selectors and the grouping clauses, so
    label_replace arguments and `by (...)` labels are not read as metrics."""
    out, depth, i = [], 0, 0
    while i < len(q):
        c = q[i]
        if c == "{":
            depth += 1
        elif c == "}":
            depth = max(0, depth - 1)
        if c == '"':
            j = i + 1
            while j < len(q) and q[j] != '"':
                j += 2 if q[j] == "\\" else 1
            if depth:
                out.append(q[i:j + 1])
            else:
                out.append('""')
            i = j + 1
            continue
        out.append(c)
        i += 1
    return GROUPING.sub(" ", "".join(out))


SELECTORS = {}  # metric -> [[(label, op, value), ...]], filled by catalog()
SHARED = {}  # label -> values every metric uses, most filtered first


def catalog():
    """{metric: {label: [values seen in the corpus]}} from the PromQL corpus."""
    with open(os.path.join(CORPUS, "promql.json")) as f:
        queries = [e["query"] for e in json.load(f)]
    out, group_counts = {}, {}
    for q in queries:
        grouping = set()
        for g in GROUPING.findall(q):
            grouping.update(k.strip() for k in g.split(",") if k.strip())
        bare = strip_outside_braces(q)
        for m in SELECTOR.finditer(bare):
            name, body = m.group(1), m.group(2)
            if name in KEYWORDS or name.isdigit() or name.startswith(":"):
                continue
            # A bare word followed by "(" is a function, not a metric.
            rest = bare[m.end():].lstrip()[:1]
            if body is None and rest == "(":
                continue
            labels = out.setdefault(name, {})
            matchers = MATCHER.findall(body or "")
            if matchers:
                found = SELECTORS.setdefault(name, [])
                if matchers not in found and len(found) < 8:
                    found.append(matchers)
            for key, op, value in matchers:
                vals = labels.setdefault(key, [])
                for v in literal_values(op, value):
                    if v and v not in vals and len(vals) < 4:
                        vals.append(v)
            for key in grouping:
                group_counts.setdefault(name, collections.Counter())[key] += 1
    # Matcher labels always stay; grouping labels are added by how often the
    # corpus groups this metric by them, up to MAX_LABELS. VictoriaMetrics
    # drops labels past -maxLabelsPerTimeseries (40), which would change the
    # series identity on one side only.
    for name, counts in group_counts.items():
        labels = out[name]
        for key, _ in counts.most_common():
            if len(labels) >= MAX_LABELS:
                break
            labels.setdefault(key, [])
    # One value list per label across all metrics, ordered by how often the
    # corpus filters on each value: series i of every metric then carries the
    # same cluster, node, pod..., so `on (...)` joins between metrics meet.
    shared = {}
    for q in queries:
        for key, op, value in MATCHER.findall(strip_outside_braces(q)):
            for v in literal_values(op, value):
                if v:
                    shared.setdefault(key, collections.Counter())[v] += 1
    SHARED.clear()
    SHARED.update({key: [v for v, _ in counts.most_common(4)] for key, counts in shared.items()})
    for labels in out.values():
        for key in labels:
            if key in shared:
                labels[key] = [v for v, _ in shared[key].most_common(4)]
    return out


def kind(name):
    if name.endswith("_bucket"):
        return "histogram"
    if name.endswith(("_total", "_count", "_sum")) or name == "node_cpu_seconds_total":
        return "counter"
    if name.endswith("_info") or name in ("artemis_pod_tags", "artemis_pod_owner", "kube_pod_owner"):
        return "info"
    return "gauge"


BUCKETS = ["0.005", "0.01", "0.05", "0.1", "0.25", "0.5", "1", "2.5", "5", "+Inf"]


def series(scale):
    """[(labels, kind, seed)] for every metric in the catalog."""
    per_metric = SCALES[scale][0]
    out = []
    for name, labels in sorted(catalog().items()):
        k = kind(name)
        keys = sorted(set(labels) - {"__name__", "le"})
        for i in range(per_metric):
            lab = {"__name__": name, "job": "hubgen", "instance": f"hubgen-{i}"}
            for key in keys:
                seen = labels[key]
                # Series 0 takes the first value seen for every label, so a
                # query filtering on several labels at once finds it.
                lab[key] = seen[i % len(seen)] if seen and i < len(seen) else f"{key}-{i}"
            emit(out, lab, k, i * 31)
        # One series per distinct selector the corpus uses on this metric,
        # satisfying all of its matchers, with every other label at the
        # first shared value, so joins on cluster/namespace/pod meet.
        base = {key: (SHARED.get(key) or [f"{key}-0"])[0] for key in keys}
        made = set()
        for j, matchers in enumerate(SELECTORS.get(name, [])):
            lab = {"__name__": name, "job": "hubgen", "instance": f"hubgen-s{j}", **base}
            ok = True
            for key, op, value in matchers:
                if key in ("__name__", "le"):
                    continue
                accepted = literal_values(op, value)
                if accepted:
                    lab[key] = accepted[0]
                elif op in ("!=", "!~"):
                    rx = re.compile(value if op == "!~" else re.escape(value))
                    for candidate in (SHARED.get(key) or []) + [f"{key}-0", f"{key}-x"]:
                        if not rx.fullmatch(candidate):
                            lab[key] = candidate
                            break
                else:
                    ok = False
            identity = tuple(sorted((k2, v) for k2, v in lab.items() if k2 != "instance"))
            if ok and identity not in made:
                made.add(identity)
                emit(out, lab, k, 7 + j * 13)
    return out


def emit(out, lab, k, seed):
    if k == "histogram":
        for b, le in enumerate(BUCKETS):
            out.append(({**lab, "le": le}, "histogram", seed + b))
    else:
        out.append((lab, k, seed))


def value(kind_, seed, step_index, bucket=None):
    if kind_ == "info":
        return 1.0
    if kind_ in ("counter", "histogram"):
        rate = 1 + seed % 7
        return float(rate * step_index + seed)
    return float((seed * 7) % 100 + (step_index // 4) % 10)


def varint(n):
    out = bytearray()
    while n > 127:
        out.append((n & 127) | 128)
        n >>= 7
    out.append(n)
    return bytes(out)


def field(tag, payload):
    return varint(tag * 8 + 2) + varint(len(payload)) + payload


def snappy_literal(raw):
    """A valid raw-Snappy block holding raw as one literal (no compression)."""
    n = len(raw) - 1
    width = (n.bit_length() + 7) // 8 or 1
    head = bytes([n << 2]) if n < 60 else bytes([(59 + width) << 2]) + n.to_bytes(width, "little")
    return varint(len(raw)) + head + raw


def remote_write_batches(scale, end_s, max_samples=10_000):
    """Prometheus remote-write 1.0 bodies covering the scale's time window."""
    _, interval, hours = SCALES[scale]
    steps = hours * 3600 // interval
    start = end_s - steps * interval
    all_series = series(scale)
    batch, count = bytearray(), 0
    for labels, k, seed in all_series:
        enc = b"".join(field(1, field(1, key.encode()) + field(2, str(val).encode()))
                       for key, val in sorted(labels.items()))
        samples = b"".join(
            field(2, b"\x09" + struct.pack("<d", value(k, seed, s)) + b"\x10" + varint((start + s * interval) * 1000))
            for s in range(steps + 1))
        batch.extend(field(1, enc + samples))
        count += steps + 1
        if count >= max_samples:
            yield snappy_literal(bytes(batch)), count
            batch, count = bytearray(), 0
    if batch:
        yield snappy_literal(bytes(batch)), count


def summary(scale):
    s = series(scale)
    _, interval, hours = SCALES[scale]
    return {"metrics": len(catalog()), "series": len(s), "samples": len(s) * (hours * 3600 // interval + 1),
            "interval_s": interval, "hours": hours}


if __name__ == "__main__":
    for name in SCALES:
        print(name, summary(name))


# --- Logs -----------------------------------------------------------------
# Stream labels and logfmt fields are the ones the LogQL corpus selects,
# filters, unwraps and groups by (Loki's index labels on the hub are cluster,
# namespace, pod, container, node, service_name, source, platform, project,
# env).

LOG_WORKSPACES = [("auth-prod", "auth-prod"), ("lab", "demo"), ("demo-shop-dev", "demo-shop-dev")]
LOG_SOURCES = ["rum", "mobile", "dbo", "app", "artemis-sbom", "artemis-threat"]
LOG_SCALES = {
    # services per workspace and source, seconds between lines, hours
    "small": (2, 20, 2),
    "medium": (6, 5, 2),
}
KINDS = {
    "rum": ["event", "measurement", "exception", "event", "log"],
    "mobile": ["crash", "anr", "app_start", "freeze", "request", "replay", "screen", "session"],
    "dbo": ["query_association", "statement", "sample"],
}


def log_streams(scale):
    services = LOG_SCALES[scale][0]
    out = []
    for cluster, project in LOG_WORKSPACES:
        for source in LOG_SOURCES:
            for s in range(services):
                out.append({"cluster": cluster, "project": project, "source": source,
                            "service_name": ["checkout", "payments", "catalog", "search", "auth", "orders"][s],
                            "namespace": project, "env": "prod" if "prod" in project else "dev"})
    # The agent's own logs (the Artemis self-monitoring page).
    out.append({"cluster": "checkout", "namespace": "artemis", "container": "agent",
                "pod": "artemis-sensor-cluster-0", "service_name": "artemis-sensor"})
    return out


def log_line(stream, n):
    src = stream.get("source", "agent")
    kinds = KINDS.get(src, ["log"])
    kind = kinds[n % len(kinds)]
    f = [("level", ["info", "warn", "error"][n % 3]), ("kind", kind), ("session_id", f"s{n % 13}"),
         ("user_id", f"u{n % 7}")]
    if src == "rum":
        f += [("type", "web-vitals" if kind == "measurement" else "fetch"),
              ("cls", f"{(n % 10) / 100:.2f}"), ("lcp", str(800 + n % 900)), ("inp", str(40 + n % 300)),
              ("fcp", str(300 + n % 500)), ("ttfb", str(50 + n % 400)),
              ("page_url", f"https://app.example/{['home', 'cart', 'pay'][n % 3]}"),
              ("browser_name", ["Chrome", "Safari", "Firefox"][n % 3]),
              ("browser_os", ["Windows", "macOS", "Android"][n % 3]),
              ("event_data_http_response_status_code", ["200", "404", "500", "201"][n % 4]),
              ("app_component", ["header", "checkout"][n % 2]),
              ("event_name", ["faro.performance.navigation", "view_changed", "faro.tracing.fetch"][n % 3])]
    elif src == "mobile":
        f += [("app_version", f"1.{n % 3}.0"), ("start_type", ["cold", "warm"][n % 2]),
              ("duration_ms", str(100 + n % 2000)), ("ttfd_ms", str(500 + n % 900)),
              ("ttid_ms", str(300 + n % 700)), ("memory_mb", str(100 + n % 400)),
              ("frames_total", str(600 + n % 60)), ("frames_slow", str(n % 30)), ("frames_frozen", str(n % 4)),
              ("time_spent_ms", str(1000 + n % 9000)), ("screen", ["Home", "Cart"][n % 2]),
              ("http_method", ["GET", "POST"][n % 2]), ("http_route", ["/api/cart", "/api/pay"][n % 2]),
              ("status", ["200", "404", "503"][n % 3]), ("error_type", ["", "timeout"][n % 2]),
              ("graphql_operation", ["GetCart", "Pay"][n % 2]), ("graphql_type", "query"),
              ("graphql_outcome", ["ok", "error"][n % 2]), ("response_size", str(200 + n % 5000)),
              ("os_name", ["Android", "iOS"][n % 2]), ("os_version", ["14", "17"][n % 2]),
              ("device_type", "phone"), ("device_model", ["Pixel 8", "iPhone 15"][n % 2]),
              ("device_manufacturer", ["Google", "Apple"][n % 2]), ("network_type", ["wifi", "cellular"][n % 2]),
              ("network_carrier", ["Telkomsel", "XL"][n % 2]), ("geo_country", "ID"),
              ("geo_city", ["Jakarta", "Bandung"][n % 2]), ("install_source", "play"),
              ("app_env", "prod"), ("user_role", ["member", "admin"][n % 2]),
              ("user_name", f"user{n % 7}"), ("user_email", f"user{n % 7}@example.test")]
    elif src == "dbo":
        f += [("op", kind), ("queryid", f"q{n % 5}"), ("duration_ms", str(1 + n % 300))]
    else:
        # Application logs: some mention the endpoint and carry a trace ID,
        # as the APM pages' log panels look for.
        f += [("msg", ["checkout completed", "cart updated", "payment failed"][n % 3])]
        if n % 2:
            f += [("trace_id", f"{n * 2654435761 % 2**64:016x}{n:016x}")]
    return " ".join(f'{k}="{v}"' if (" " in v or v == "") else f"{k}={v}" for k, v in f)


def log_push_bodies(scale, end_s, max_lines=1500):
    """Loki JSON push bodies covering the scale's window (nanosecond strings)."""
    _, every, hours = LOG_SCALES[scale]
    steps = hours * 3600 // every
    start = end_s - steps * every
    streams, lines = [], 0
    for i, labels in enumerate(log_streams(scale)):
        # Each stream is offset by its index so timestamps do not all collide.
        values = []
        for s in range(steps):
            value = [str((start + s * every) * 10**9 + i * 1000), log_line(labels, s + i)]
            # RUM, mobile and database logs carry their kind (op for the
            # database) as structured metadata: the hub's queries filter on it
            # before any parser stage.
            kinds = KINDS.get(labels.get("source", ""))
            if kinds:
                value.append({"op" if labels["source"] == "dbo" else "kind": kinds[(s + i) % len(kinds)]})
            values.append(value)
        streams.append({"stream": labels, "values": values})
        lines += len(values)
        if lines >= max_lines:
            yield json.dumps({"streams": streams}).encode(), lines
            streams, lines = [], 0
    if streams:
        yield json.dumps({"streams": streams}).encode(), lines


def log_summary(scale):
    _, every, hours = LOG_SCALES[scale]
    n = len(log_streams(scale))
    return {"streams": n, "lines": n * hours * 3600 // every, "every_s": every, "hours": hours}


# --- Traces ---------------------------------------------------------------
# OTLP/protobuf ExportTraceServiceRequest, encoded by hand so neither side
# needs an SDK. Resource and span attributes are the ones the TraceQL corpus
# filters and groups by. Each trace is a server span with a database client
# child and an HTTP client child calling another service's server span, so
# structural queries (`>>`, `>`) and the service graph have edges.

TRACE_WORKSPACES = [("auth-prod", "auth-prod"), ("lab", "demo"), ("demo-shop-dev", "demo-shop-dev"),
                    ("aureva-dev", "aureva-dev"), ("daicast-prod", "daicast-prod")]
TRACE_SERVICES = ["checkout", "chat-gateway", "chat-backend", "be-auth-idp", "be-demo-app"]
TRACE_SCALES = {
    # seconds between traces per service, minutes of data ending now.
    # Tempo's TraceQL metrics only count spans that arrive close to their own
    # time (backfilled spans answer zero even with the slack widened), so the
    # window is short and sent as it ends.
    "small": (10, 15),
    "medium": (1, 15),
}
KIND = {"internal": 1, "server": 2, "client": 3, "producer": 4, "consumer": 5}


def _fixed64(tag, n):
    return varint(tag * 8 + 1) + struct.pack("<Q", n)


def _varint_field(tag, n):
    return varint(tag * 8) + varint(n)


def _kv(key, value):
    if isinstance(value, bool):
        any_value = _varint_field(2, int(value))
    elif isinstance(value, int):
        any_value = _varint_field(3, value)
    elif isinstance(value, float):
        any_value = _fixed64(4, struct.unpack("<Q", struct.pack("<d", value))[0])
    else:
        any_value = field(1, str(value).encode())
    return field(1, key.encode()) + field(2, any_value)


def _span(trace_id, span_id, parent, name, kind, start, end, attrs, error=None):
    body = field(1, trace_id) + field(2, span_id)
    if parent:
        body += field(4, parent)
    body += field(5, name.encode()) + _varint_field(6, KIND[kind]) + _fixed64(7, start) + _fixed64(8, end)
    body += b"".join(field(9, _kv(k, v)) for k, v in attrs.items())
    status = field(2, error.encode()) + _varint_field(3, 2) if error else _varint_field(3, 0)
    body += field(15, status)
    return body


def _resource_spans(resource, spans):
    res = field(1, b"".join(field(1, _kv(k, v)) for k, v in resource.items()))
    scope = field(1, field(1, b"hubgen"))
    return field(1, res + field(2, scope + b"".join(field(2, s) for s in spans)))


def trace_requests(scale, end_s, max_traces=100):  # Artemis takes 256 ResourceSpans per request
    """[(protobuf ExportTraceServiceRequest, span count)] covering the window."""
    every, minutes = TRACE_SCALES[scale]
    steps = minutes * 60 // every
    start_s = end_s - steps * every
    out, buf, traces, spans = [], bytearray(), 0, 0
    n = 0
    for w, (cluster, project) in enumerate(TRACE_WORKSPACES):
        for si, service in enumerate(TRACE_SERVICES):
            peer = TRACE_SERVICES[(si + 1) % len(TRACE_SERVICES)]
            for s in range(steps):
                n += 1
                tid = hashlib.sha256(f"t{w}-{si}-{s}".encode()).digest()[:16]
                ids = [hashlib.sha256(f"s{w}-{si}-{s}-{k}".encode()).digest()[:8] for k in range(4)]
                t0 = (start_s + s * every) * 10**9 + (w * 7 + si) * 10**6
                dur = (20 + (s * 37 + si * 11) % 480) * 10**6
                route = ["/api/orders", "/api/cart", "/healthz", "/api/pay"][s % 4]
                code = [200, 200, 404, 500, 201][s % 5]
                failed = code >= 500
                res = {"k8s.cluster.name": cluster, "artemis.project": project, "service.name": service,
                       "service.version": f"1.{s % 3}.0", "deployment.environment.name": "prod" if "prod" in project else "dev",
                       "telemetry.sdk.language": ["go", "java", "python", "dotnet", "nodejs"][si], "k8s.pod.name": f"{service}-{s % 3}"}
                # Every fourth root is named after its service, as an endpoint
                # page's structural queries expect (`name="checkout"`).
                server = _span(tid, ids[0], None, service if s % 4 == 3 else f"GET {route}", "server", t0, t0 + dur,
                               {"http.route": route, "url.path": route, "http.method": "GET", "http.request.method": "GET",
                                "http.response.status_code": code, "server.address": f"{service}.svc", "server.port": 8080,
                                "client.address": f"10.0.{w}.{s % 250}", "user_agent.original": "Mozilla/5.0",
                                "artemis.http.host": f"{service}.example"},
                               "upstream failed" if failed else None)
                db = _span(tid, ids[1], ids[0], "SELECT orders", "client", t0 + 10**6, t0 + dur // 3,
                           {"db.system": "postgresql", "db.system.name": "postgresql", "db.operation.name": "SELECT",
                            "db.namespace": "shop", "db.statement": "SELECT * FROM orders WHERE id = ?",
                            "server.address": "pg.svc", "server.port": 5432, "network.peer.address": "10.1.0.5"})
                call = _span(tid, ids[2], ids[0], "POST", "client", t0 + dur // 3, t0 + dur - 10**6,
                             {"http.request.method": "POST", "http.response.status_code": code,
                              "server.address": f"{peer}.svc", "server.port": 8080, "network.peer.address": "10.2.0.9",
                              "artemis.http.host": f"{peer}.example"},
                             "upstream failed" if failed else None)
                peer_res = {**res, "service.name": peer, "k8s.pod.name": f"{peer}-{s % 3}"}
                peer_server = _span(tid, ids[3], ids[2], "POST /internal", "server", t0 + dur // 3 + 10**6,
                                    t0 + dur - 2 * 10**6,
                                    {"http.route": "/internal", "http.response.status_code": code,
                                     "server.address": f"{peer}.svc", "server.port": 8080},
                                    "upstream failed" if failed else None)
                buf += _resource_spans(res, [server, db, call]) + _resource_spans(peer_res, [peer_server])
                traces += 1
                spans += 4
                if traces >= max_traces:
                    out.append((bytes(buf), spans))
                    buf, traces, spans = bytearray(), 0, 0
    if buf:
        out.append((bytes(buf), spans))
    return out


def trace_summary(scale):
    every, minutes = TRACE_SCALES[scale]
    traces = len(TRACE_WORKSPACES) * len(TRACE_SERVICES) * (minutes * 60 // every)
    return {"traces": traces, "spans": traces * 4, "every_s": every, "minutes": minutes}
