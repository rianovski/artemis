import assert from "node:assert/strict";
import { clientOf, httpRequestOf, queryParams } from "./observabilityHttp.ts";

// builds the URL an agent span describes
{
    const r = httpRequestOf({
      "http.request.method": "GET", "http.response.status_code": "503", "url.path": "/city/news",
      "http.route": "/city/news", "url.query": "page=378", "artemis.http.host": "shop.example.com",
      "user_agent.original": "Mozilla/5.0 (compatible; MJ12bot/v1.4.8; http://mj12bot.com/)",
    })!;
    assert.equal(r.url, "shop.example.com/city/news?page=378");
    assert.deepEqual(r.query, [["page", "378"]]);
    assert.deepEqual(r.client, { kind: "bot", name: "MJ12bot" });
}

// reads an SDK's url.full and redacts its secrets again
{
    const r = httpRequestOf({ "http.method": "POST", "url.full": "https://shop.example.co.id:443/login?next=%2Fhome&access_token=abc&email=a%40b.co", "http.status_code": "200" })!;
    assert.equal(r.host, "shop.example.co.id");
    assert.equal(r.path, "/login");
    assert.deepEqual(r.query, [["next", "/home"], ["access_token", "<redacted>"], ["email", "<redacted>"]]);
    assert.equal(r.url, "shop.example.co.id/login?next=%2Fhome&access_token=<redacted>&email=<redacted>");
}

// reads an old http.target and leaves non-HTTP spans alone
{
    assert.equal(httpRequestOf({ "http.method": "GET", "http.target": "/a?b=1", "http.host": "x.co.id:8080" })!.url, "x.co.id/a?b=1");
    assert.equal(httpRequestOf({ "db.system.name": "postgresql" }), null);
}

// keeps a URL empty when no path is known
{
    assert.equal(httpRequestOf({ "http.request.method": "POST" })!.url, "");
}

// leaves a word that merely contains key alone
{
    assert.deepEqual(queryParams("keyword=mobil&api_key=1&flag"), [["keyword", "mobil"], ["api_key", "<redacted>"], ["flag", ""]]);
}

// names probes, tools, apps and browsers
{
    assert.equal(clientOf("kube-probe/1.29")?.kind, "probe");
    assert.deepEqual(clientOf("Googlebot/2.1 (+http://www.google.com/bot.html)"), { kind: "bot", name: "Googlebot" });
    assert.deepEqual(clientOf("curl/8.4.0"), { kind: "tool", name: "curl" });
    assert.equal(clientOf("okhttp/4.12.0")?.kind, "app");
    assert.deepEqual(clientOf("Mozilla/5.0 (Windows NT 10.0) AppleWebKit/537.36 Chrome/130.0 Safari/537.36 Edg/130.0"), { kind: "browser", name: "Edge" });
    assert.equal(clientOf(""), null);
}
