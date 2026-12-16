# Web RUM: guide for web developers

Observability › Digital Experience › **RUM** shows what your users' browsers see:
sessions and page views, Web Vitals (LCP, INP, CLS, FCP, TTFB) at p75, JavaScript errors
with their stacks, failed requests, and a link from each page request to the backend
trace it started. **RUM Explorer** lists every session, view, action, error and
resource. The data comes from the page itself: nothing shows until the app sends it.

The page sends with the **Grafana Faro Web SDK** (open source, no Grafana account and
no Datadog involved) to the Artemis RUM intake.

## 1. Ask for an app key

Administrators make the project, its key and the filled-in steps in
**Manage Observability › Setup › Web RUM**. Send Lab:

- the **app name** (for example `orders-web`),
- every **address the site is served from**, scheme and host only
  (`https://orders.example.com`, `https://orders-dev.example.com`),
- the **workspace** it belongs to (the cluster/project you pick on the Observability page).

You get back one **app key** per app. The intake accepts it only from the addresses you
listed, so a key copied to another site is refused. A browser shows the key to anyone, so
treat it as public: never put another credential in its place.

## 2. Add the SDK

With a bundler (npm, Vite, webpack, Next.js):

```bash
npm install @grafana/faro-web-sdk@2.12.1 @grafana/faro-web-tracing@2.12.1
```

Run this once, as early as possible (the app's entry file, before rendering):

```ts
import { getWebInstrumentations, initializeFaro } from "@grafana/faro-web-sdk";
import { TracingInstrumentation } from "@grafana/faro-web-tracing";

initializeFaro({
  url: "https://intake.example.com/artemis/rum/v1/collect",
  apiKey: import.meta.env.VITE_ARTEMIS_RUM_KEY, // the app key from step 1
  app: {
    name: "orders-web",
    version: import.meta.env.VITE_APP_VERSION,
    release: import.meta.env.VITE_BUILD_ID, // the CI build id: picks the right source maps
    environment: "prod",
  },
  instrumentations: [
    ...getWebInstrumentations(),
    new TracingInstrumentation({
      instrumentationOptions: {
        // your own APIs only: they receive `traceparent`, which links the trace
        propagateTraceHeaderCorsUrls: [/^https:\/\/api\.orders\.example\.com\//],
      },
    }),
  ],
});
```

Without a bundler, put this in `<head>` before the app's own scripts:

```html
<script src="https://unpkg.com/@grafana/faro-web-sdk@2.12.1/dist/bundle/faro-web-sdk.iife.js"></script>
<script src="https://unpkg.com/@grafana/faro-web-tracing@2.12.1/dist/bundle/faro-web-tracing.iife.js"></script>
<script>
  GrafanaFaroWebSdk.initializeFaro({
    url: "https://intake.example.com/artemis/rum/v1/collect",
    apiKey: "<app key>",
    app: { name: "orders-web", version: "1.4.0", release: "<build id>", environment: "prod" },
    instrumentations: [
      ...GrafanaFaroWebSdk.getWebInstrumentations(),
      new GrafanaFaroWebTracing.TracingInstrumentation(),
    ],
  });
</script>
```

The backend API must allow the `traceparent` header in its CORS settings
(`Access-Control-Allow-Headers`), or the browser blocks the request. Leave
`propagateTraceHeaderCorsUrls` out until it does.

## 3. Optional calls

| Call | Use |
|---|---|
| `faro.api.setUser({ id, username, email, attributes: { role } })` | after login. The page shows who a session belongs to; an administrator can have the hub keep only a hash (Keys, sites & settings › Hash user id, name and email) |
| `faro.api.resetUser()` | on logout |
| `faro.api.pushError(error, { context })` | a handled error worth seeing |
| `faro.api.pushEvent("order.submitted", { step })` | a business event |
| `faro.api.setView({ name: "Order detail" })` | single-page apps whose URL does not name the screen |

`faro` is exported by `@grafana/faro-web-sdk` (or `GrafanaFaroWebSdk.faro` without a bundler).

## 4. Source maps (readable stacks)

Publish each bundle's `.map` file next to the bundle, on the same address, and keep the
`//# sourceMappingURL=` comment at the end of the bundle (Vite: `build.sourcemap: true`;
webpack: `devtool: "source-map"`). The intake downloads a map only from the addresses
registered in step 1 and keeps it per script and `app.release`, so set `release` to
the build id and a new build is never read with an old map. A site the intake cannot reach keeps showing minified stacks;
everything else still works.

## Check that it works

1. Open the site and click through a few pages. Faro sends in batches; switching tab
   flushes them.
2. In the browser's developer tools, the requests to `/rum/v1/collect` answer `202`.
3. Open Observability › Digital Experience › RUM for the workspace. Data appears within
   a few minutes; a quiet app may only show over the 7d range.

| Answer | Meaning |
|---|---|
| `202` | accepted |
| `401` | the app key is wrong |
| `403` | the page's address is not one registered for that key (ask Lab to add it) |
| `429` | too much at once: do not push an event per frame or per keystroke |
| `400` | the body is not a Faro payload |
| CORS error in the console | the address is not registered, or a proxy strips the headers |

## For the platform team: registering an app

Use Manage Observability › Setup › Web RUM (project, sites and key in one
place; the hub picks the key up within about two minutes). Adding a web app
asks where its data goes:

- **With a cluster project** of the workspace: one project. The RUM reports
  under the cluster's pair next to its services, so every menu of that
  project has data; frontends are told apart by Application (the app name each
  page sends). The cluster project holds the key and the sites.
- **Its own project** (`web/<slug>`): for a site not deployed on those
  clusters. Only its Web Apps page has data.

Either can change later without a redeploy, because the key moves with the
data: a web project's Keys dialog has **Join a cluster project** (the web
project is removed), a cluster project's Web RUM dialog has **Move to its own
web project** and **Stop web RUM** (revokes its keys, removes its sites).
Data sent before a move stays under the old pair. A web project is deleted
with Remove on the Workspaces tab.

Mobile apps have the same three moves (Setup › Mobile app, or **Mobile app**
on a cluster project): **Join a cluster project** from a mobile project's
Keys dialog (its keys and settings — journeys, R8 project, remote config,
vital bands — move to the cluster), **Move to its own mobile project** and
**Stop the mobile app** on the cluster. A cluster project holds at most one
mobile app, because it reports under one app name with one set of settings;
clusters that already have one are not offered. A cluster project's keys say
which app they are for (`web` or `mobile`), so rotating one app's key leaves
the other's working. User hashing is one setting for both apps of a cluster.

The hand-made way below is only for apps registered before workspaces:

Web apps share the mobile intake (`artemis-mobile` in `artemis-hub`, chart value
`hub.mobile.apps`). Add an entry with the site's addresses as `origins`:

```yaml
hub:
  mobile:
    apps:
      - name: orders-web          # replaces whatever name the page sends
        key_env: ORDERS_WEB_KEY   # the variable holding the key
        cluster: aks-orders       # the workspace it shows under
        project: orders
        env: prod
        origins: ["https://orders.example.com"]
```

Put a random key (`openssl rand -hex 24`) under `ORDERS_WEB_KEY` in Secret
`artemis-mobile-keys`, then `helm upgrade --reset-then-reuse-values` with the new chart
values. The browser intake is `/rum/v1/collect` on the edge (POST and the CORS preflight
only). An app without `origins` is mobile-only and is refused from every browser.
