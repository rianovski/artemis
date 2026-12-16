// Line-of-code demo for Artemis Insight Error Tracking (phase 17.0).
//
// A tiny HTTP server that fails on /checkout with a stack two functions deep.
// Run with APM on for its namespace and the pod annotated with
// artemis.example.com/commit and artemis.example.com/repository: the OpenTelemetry HTTP
// instrumentation records the exception, and Error Tracking links each frame
// of this file to its line at that commit. It calls itself every 30 seconds.
const http = require("http");

const PORT = 8080;

function priceOf(cart) {
  if (!cart.customer) {
    // One message for every cart, so Error Tracking groups them in one issue.
    throw new Error("cart has no customer");
  }
  return cart.items.reduce((sum, item) => sum + item.price, 0);
}

function checkout(cart) {
  const total = priceOf(cart);
  return { id: cart.id, total };
}

const server = http.createServer((req, res) => {
  if (req.url === "/checkout") {
    const order = checkout({ id: Date.now(), items: [{ price: 10 }] });
    res.end(JSON.stringify(order));
    return;
  }
  res.end("ok");
});

// A failed request must not stop the demo.
process.on("uncaughtException", (err) => console.error(err.stack));

server.listen(PORT, () => console.log(`line-of-code demo on :${PORT}`));

setInterval(() => {
  const req = http.get({ port: PORT, path: "/checkout", timeout: 2000 }, (res) => res.resume());
  req.on("timeout", () => req.destroy());
  req.on("error", () => {});
}, 30000);
