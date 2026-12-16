#!/usr/bin/env python3
"""Bounded scrape source and OTLP capture receiver for upstream compatibility tests."""

from collections import deque
import gzip
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import threading

from opentelemetry.proto.collector.metrics.v1.metrics_service_pb2 import (
    ExportMetricsServiceRequest,
    ExportMetricsServiceResponse,
)

records = deque(maxlen=1000)
lock = threading.Lock()


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def reply(self, status, body, content_type):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/healthz":
            self.reply(200, b"ok", "text/plain")
        elif self.path == "/metrics":
            self.reply(200, (
                '# TYPE fixture_temperature gauge\n'
                'fixture_temperature{rack="a"} 23.5 1700000000000\n'
                '# TYPE fixture_requests_total counter\n'
                'fixture_requests_total{method="GET"} 7\n'
                'discarded_metric 999\n'
            ).encode(), "text/plain; version=0.0.4")
        elif self.path == "/state":
            with lock:
                body = json.dumps(list(records), allow_nan=False).encode()
            self.reply(200, body, "application/json")
        else:
            self.reply(404, b"", "text/plain")

    def do_POST(self):
        if self.path not in ("/capture", "/capture/a", "/capture/b"):
            self.reply(404, b"", "text/plain")
            return
        size = int(self.headers.get("Content-Length", "0"))
        if size > 1_048_576:
            self.reply(413, b"", "text/plain")
            return
        body = self.rfile.read(size)
        if self.headers.get("Content-Encoding") == "gzip":
            body = gzip.decompress(body)
        request = ExportMetricsServiceRequest.FromString(body)
        captured = []
        for resource in request.resource_metrics:
            resource_labels = {kv.key: kv.value.string_value for kv in resource.resource.attributes}
            for scope in resource.scope_metrics:
                for metric in scope.metrics:
                    kind = metric.WhichOneof("data")
                    assert kind in ("gauge", "sum"), kind
                    data = getattr(metric, kind)
                    for point in data.data_points:
                        captured.append({
                            "route_tenant": self.path.rsplit("/", 1)[-1] if self.path != "/capture" else None,
                            "name": metric.name,
                            "kind": kind,
                            "value": getattr(point, point.WhichOneof("value")),
                            "timestamp_ns": point.time_unix_nano,
                            "labels": {kv.key: kv.value.string_value for kv in point.attributes},
                            "resource": resource_labels,
                            "scope": scope.scope.name,
                            "temporality": data.aggregation_temporality if kind == "sum" else None,
                            "monotonic": data.is_monotonic if kind == "sum" else None,
                        })
        with lock:
            records.extend(captured)
        self.reply(200, ExportMetricsServiceResponse().SerializeToString(), "application/x-protobuf")


if __name__ == "__main__":
    ThreadingHTTPServer(("0.0.0.0", 9090), Handler).serve_forever()
