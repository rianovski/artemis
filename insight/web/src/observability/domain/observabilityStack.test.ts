import assert from "node:assert/strict";
import { foldFrames, frameLocation, parseStack } from "./observabilityStack.ts";
import { diagnoseError } from "./observabilityDiagnose.ts";

// Java: the deepest "Caused by" decides, at its first application frame.
const java = parseStack(`java.lang.RuntimeException: order failed
\tat com.shop.api.OrderController.place(OrderController.java:58)
\tat org.springframework.web.servlet.FrameworkServlet.service(FrameworkServlet.java:897)
Caused by: java.lang.NullPointerException: Cannot invoke "Customer.getId()" because "customer" is null
\tat java.base/java.util.Objects.requireNonNull(Objects.java:233)
\tat com.shop.orders.OrderService.price(OrderService.java:42)
\tat com.shop.orders.OrderService.place(OrderService.java:30)
\t... 12 more`);
assert.equal(java.language, "java");
assert.equal(java.exceptions[0], "java.lang.RuntimeException: order failed");
assert.match(java.exceptions[1], /NullPointerException/);
assert.equal(frameLocation(java.frames[java.culprit]), "OrderService.java:42");
assert.equal(java.frames[java.culprit].fn, "com.shop.orders.OrderService.price");
assert.equal(java.frames.find((f) => f.fn.startsWith("org.springframework"))?.inApp, false);

// Python: innermost call is printed last.
const py = parseStack(`Traceback (most recent call last):
  File "/usr/local/lib/python3.12/site-packages/flask/app.py", line 880, in full_dispatch_request
    rv = self.dispatch_request()
  File "/app/orders/views.py", line 21, in create
    total = price(items)
  File "/app/orders/pricing.py", line 9, in price
    return sum(i["amount"] for i in items) / len(items)
ZeroDivisionError: division by zero`);
assert.equal(py.language, "python");
assert.equal(frameLocation(py.frames[py.culprit]), "pricing.py:9");
assert.equal(py.frames[0].inApp, false);

// Go panic: function line, then file line.
const go = parseStack(`panic: runtime error: invalid memory address or nil pointer dereference
goroutine 42 [running]:
runtime.panicmem()
\t/usr/local/go/src/runtime/panic.go:261 +0x48
github.com/shop/orders/internal/pricing.Total(0x0)
\t/src/internal/pricing/total.go:17 +0x1d
main.handler(...)
\t/src/main.go:88 +0x2c`);
assert.equal(go.language, "go");
assert.equal(frameLocation(go.frames[go.culprit]), "total.go:17");
assert.equal(go.frames[go.culprit].fn, "github.com/shop/orders/internal/pricing.Total");

// Node.js with node_modules frames.
const node = parseStack(`TypeError: Cannot read properties of undefined (reading 'id')
    at priceOf (/app/src/pricing.js:12:20)
    at Layer.handle [as handle_request] (/app/node_modules/express/lib/router/layer.js:95:5)
    at process.processTicksAndRejections (node:internal/process/task_queues:95:5)`);
assert.equal(node.language, "javascript");
assert.equal(frameLocation(node.frames[node.culprit]), "pricing.js:12");
assert.equal(node.frames[node.culprit].column, 20);
assert.equal(node.frames[1].inApp, false);

// .NET with line numbers.
const net = parseStack(`System.InvalidOperationException: Sequence contains no elements
   at System.Linq.ThrowHelper.ThrowNoElementsException()
   at Shop.Orders.OrderService.First() in /src/Orders/OrderService.cs:line 77`);
assert.equal(net.language, "dotnet");
assert.equal(frameLocation(net.frames[net.culprit]), "OrderService.cs:77");

// Library runs fold; the first frame and app frames stay.
const folded = foldFrames(java.frames, java.culprit);
assert.ok(folded.some((g) => g.kind === "folded"));
assert.ok(folded.some((g) => g.kind === "frame" && g.index === java.culprit));

// Nothing recognised: no frames, no culprit, the text kept as the header.
const none = parseStack("something went wrong");
assert.equal(none.frames.length, 0);
assert.equal(none.culprit, -1);
assert.equal(none.language, "unknown");

// Diagnoses: matched by type and message, then status; numbers need word edges.
assert.equal(diagnoseError("java.lang.NullPointerException", "x is null")?.title, "Null or missing value");
assert.equal(diagnoseError("", "dial tcp 10.0.0.1:5432: connect: connection refused")?.side, "a dependency");
assert.equal(diagnoseError("", "context deadline exceeded")?.title, "Timeout");
assert.equal(diagnoseError("", "pq: duplicate key value violates unique constraint")?.title, "Duplicate record");
assert.equal(diagnoseError("", "", "503")?.title, "Dependency unavailable");
assert.equal(diagnoseError("", "", "500")?.title, "Internal server error");
assert.equal(diagnoseError("", "listening on port 4013"), null);
assert.equal(diagnoseError("", ""), null);

// Root cause: the deepest failing span with no failing child.
import { rootCause } from "./observabilityDiagnose.ts";
const spans = [
  { id: "a", parent_id: "", error: true, depth: 0, start_ms: 0 },
  { id: "b", parent_id: "a", error: true, depth: 1, start_ms: 1 },
  { id: "c", parent_id: "b", error: false, depth: 2, start_ms: 2 },
  { id: "d", parent_id: "b", error: true, depth: 2, start_ms: 3 },
  { id: "e", parent_id: "a", error: false, depth: 1, start_ms: 4 },
];
const rc = rootCause(spans);
assert.equal(rc.cause?.id, "d");
assert.deepEqual(rc.chain.map((s) => s.id), ["a", "b", "d"]);
assert.equal(rc.branches, 1);
assert.equal(rootCause(spans.map((s) => ({ ...s, error: false }))).cause, null);
