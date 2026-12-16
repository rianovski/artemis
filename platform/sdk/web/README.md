# Artemis web RUM core

Internal implementation; this package is not published. Build with `npm ci && npm run build` in this directory. An application in this checkout can import `dist/index.js` or install this directory as a local package.

```ts
import { createRum } from '@artemis/rum-web';

const rum = createRum({
  endpoint: 'https://rum.example.com',
  projectKey: PUBLIC_PROJECT_KEY,
  application: 'storefront',
  release: '1.0.0',
  buildId: 'web-build-123',
  allowedAttributes: ['category', 'quantity'],
  instrumentation: {
    navigation: true,
    errors: true,
    performance: true,
    network: true,
    routeName: () => '/products/:product',
  },
  traceOrigins: ['https://api.example.com'],
});

// Call from the application's consent decision, not unconditionally at startup.
rum.setConsent({ rum: true, replay: false });
rum.addAction('add-to-cart', { category: 'books', quantity: 1 });
// Explicit views are also available when automatic navigation is disabled.
rum.startView('/checkout');
await rum.flush();

// Call on login, logout or an account switch, before recording the next account.
// This keeps the consent decision and starts a fresh local session on next upload.
rum.resetAccount();

// Revoking consent aborts requests and drops queued data and write credentials.
rum.setConsent({ rum: false, replay: false });
rum.destroy();
```

The project key permits untrusted ingestion; it is deliberately visible to browser users. Never put private reader/erase credentials in an application bundle. Use the service's public listener and configure the application's exact origin. Remote endpoints require HTTPS. Cookies are omitted and redirects rejected.

## Capture and privacy

No event, sanitizer, instrumentation listener or network request runs before RUM consent. Initial navigation, successful History `pushState`/`replaceState`, `popstate`, cached-page restoration, `error` and `unhandledrejection` are opt-in. Actions and custom events are explicit. Route names must be application-defined templates: the SDK does not collect the page URL or DOM. Query/fragment suffixes and control characters are removed from event names. This is not a general PII detector; do not put user-entered text or identifiers in names.

Optional performance instrumentation reports numeric CLS/FCP/INP/LCP/TTFB values and explicit missing/unsupported state. It retains bounded numeric aggregation rather than PerformanceEntry/DOM attribution objects, and disconnects observers/listeners on revocation. Metric instances have random IDs; repeated reports update an instance and must not be summed as independent observations. Initial TTFB/FCP values match the pinned web-vitals comparison fixture in Chromium. Full browser and soft-navigation metric parity is still being validated. See the [upstream attribution notice](THIRD_PARTY_NOTICES.md).

Optional network instrumentation wraps fetch/XHR and observes other resource timings. Events contain method, duration, status when known, failure flag and transport; they omit URL, bodies and headers. Fetch duration ends at response headers; XHR duration ends at `loadend`, while other resources use their resource timing duration. At most 256 fetch/XHR captures can be in flight; the application may make further requests normally. Removing consent restores SDK-owned wrappers and ignores late callbacks without aborting application requests.

Trace context is generated only for exact `traceOrigins` and fetch requests that already specify `redirect: 'error'` or `'manual'`. Requests that follow redirects, XHR and no-cors requests receive no injected context because browsers cannot reliably restrict forwarding of custom headers at each redirect. Existing application tracing is preserved without claiming ownership of its span. Use `fetch(url, { redirect: 'error' })` where that redirect policy fits the application. The SDK does not change redirect behavior to make tracing work.

Attributes are flat primitives, explicitly allowlisted, and limited to 32 per event. Sensitive attribute keys remain denied even if allowlisted. Property getters are not invoked. Strings are bounded before entering the queue. Error details default to the generic name `Error`; an optional application-owned `sanitizeError` can supply a safe grouping name and allowlisted attributes. A failing sanitizer drops the event instead of falling back to raw details.

`replay: true` does not activate a recorder: replay is not implemented in this package. This core currently does not capture DOM, screenshots, request/response bodies, headers, cookies, storage, raw stacks or source maps. Consent revocation removes local data; remote deletion requires the private erase API.

### JavaScript error frames

Without explicit artifact bindings, `captureError` stays generic and never reads `Error.stack`. Opt in for known generated assets with build configuration:

```ts
symbolArtifacts: [{ artifactId: 'bundle-debug-id', url: 'https://assets.example/app.abc123.js' }]
```

Configure at most 32 exact absolute HTTPS asset URLs; loopback HTTP is allowed for local fixtures. Credentials, query strings, fragments, duplicate URLs and invalid artifact IDs are rejected. Bindings are copied when the client is created. There is no origin, basename, filename or release fallback. The configured release/build/application still select the session and cannot be overridden by a stack frame.

After RUM consent, manual errors and opt-in `error`/`unhandledrejection` listeners use the same frame capture path. A bounded parser recognizes V8 and Firefox/Safari frame locations, then matches only exact configured asset URLs. It sends at most 64 typed frames containing `artifact_id`, optional static `architecture`, and checked zero-based `generated_line`/`generated_column`. JavaScript columns use UTF-16 units. Unknown assets, local/relative paths, eval frames, malformed positions and oversized stacks are omitted. Raw error messages, function names, stack strings and captured asset URLs never enter the upload queue. A throwing stack getter or unsupported stack format leaves the error generic.

CI must upload the matching flat JavaScript source map to the private `symbols:write` endpoint under the same platform/application/release/build/artifact/architecture binding. The browser does not fetch or upload source maps. Authorized readers resolve only stored errors through the [private symbol API](../../docs/reference/rum-symbols.md); missing bindings remain unresolved and native formats remain unsupported. Error groups still use generic name/type grouping.

`test/symbols.test.mjs` verifies parser boundaries, exact matches, copied configuration, default/revoked consent and reentrant account/consent changes. `test/integration.mjs` builds and serves a real minified fixture with an external esbuild source map, captures manual and observed Chromium errors, uploads that map through the private Rust route, and compares resolved positions with the independent `source-map-js` consumer. The fixture contains a non-BMP character before the generated throw position to exercise UTF-16 columns. Browser Firefox/Safari execution remains separate from their parser fixtures.

## Accounts and browser navigation

`resetAccount()` retires the local queue, pending batch, session ID, capability and
producer sequence, aborts SDK uploads and ignores their late receipts. Consent
stays as selected; a reset cannot re-enable revoked consent. Navigation capture
starts a fresh template view when consent is active. Call it before recording
events for the next identity, including logout, login and account switches.
It accepts no account identifier. It does not erase data already acknowledged by
the service; use the authorized private deletion API for that operation.

Reset and consent restart reinstall optional instrumentation under a new
generation. Expiry, queue-age/seven-day retirement and permanent rejection clear
the context and pause automatic capture, exposed as `getStats().capturePaused`.
They do not generate another initial view, performance report or upload by
themselves. Explicit capture (`startView`, `addAction`, `addEvent`, `captureError`),
`setConsent({ rum: true, replay: false })`, or `resetAccount()` can resume capture
when consent permits it. Application fetch/XHR requests continue normally, but
requests begun under the retired generation cannot emit into the next session. Resource timing entries must have
started after the new generation boundary. Optional modules install asynchronously,
so traffic during installation can be absent; this is not complete network capture.

Initial performance capture may read buffered numeric navigation entries from
this document after consent. After an account boundary, pre-boundary buffered
entries are discarded. TTFB/FCP/LCP are reported unavailable with
`reason: account_boundary`; the old document navigation is not assigned to the
new account. CLS/INP can describe only the newly observed account interval, marked
`navigation_type: account-interval`; these are not whole-navigation Web Vitals.
A later real bfcache restoration starts new metric instances. Its FCP/LCP are
frame-based restore estimates and its TTFB is explicitly missing because no new
network navigation occurred. Chromium fixtures validate behavior, not parity
across every supported browser.

Automatic views use only `routeName()` output, defaulting to `/`; the SDK never
uses the raw location as an event name. Supply stable application route templates
and avoid manually recording the same transition when automatic capture is on.
History wrappers preserve the original receiver, arguments, return value and
exception; only successful calls produce a view. Application wrappers installed
after the SDK remain installed on cleanup. Route resolver failures do not change
application navigation.

Each document/client owns an independent in-memory session and producer stream.
Reloads and other tabs receive new identities; no cookies, localStorage,
sessionStorage or cross-tab capability exchange are used. A bfcache restoration
keeps the cached document's session/stream if still valid, emits `page_restore`
and a route view, and resets supported vital instances. Session expiry then
retires that local context normally. `page_hide` records its `persisted` flag,
but uploads during page exit have no delivery guarantee. Frozen documents can
lose queued records to the existing age limit when resumed.

Applications must propagate their own identity changes to each client/tab and
check identity when restoring a cached page; the SDK cannot infer authentication
changes in another document. Destroy clients that are no longer needed. No
cross-tab user identity or logout synchronization is claimed.

## Delivery

The default queue holds at most 256 events and 256 KiB of serialized event data in memory. A batch holds at most 64 events and 64 KiB including its envelope; oversized individual events and queue overflow drop the newest event. Data is never persisted to browser storage. The oldest event expiring after 60 seconds retires the queued stream, avoiding sequence ambiguity after an unacknowledged batch. Tab/process loss can lose queued events.

Queued data flushes every 5 seconds; set `flushIntervalMs: 0` for explicit flushing. `flush()` coalesces concurrent calls. Each flush makes at most two retries by default with bounded jitter and `Retry-After` handling. A later scheduled or explicit flush can retry the same retained batch until its age limit. Timeouts cover both headers and the bounded 8 KiB response body. Permanent 4xx responses retire the local session; 429, 5xx and network errors can retry. Delivery failures are exposed through `getStats()`, not thrown from `flush()`.

Bootstrap attempts reuse a cryptographically random client session ID and 256-bit write capability. Event retries reuse the same batch ID, sequence and serialized body. The server atomically commits deduplication and events before acknowledging. An acknowledged receipt advances the stream; expired/deleted sessions cannot be resumed. Clocks use integer wall milliseconds and monotonic milliseconds relative to the first event.

Limits are configurable through `RumOptions` and clamped to bounded ranges. Keep `maxBatchBytes` at or below the server's `body_limit_bytes`. No delivery guarantee exists during unload, offline browser termination, or storage failure.

## Validation and remaining work

`npm test` runs the transport/privacy/account-boundary unit tests without launching
a browser. After `npx playwright install chromium`, `npm run test:lifecycle` runs
five real Chromium fixtures against a local HTTP ingestion fixture: SPA History
semantics/back-forward, reset during slow requests and buffered metrics, session
expiry, independent tabs/reload, real bfcache restoration, and rejection without
an automatic session loop. It uses the full
Chromium channel rather than headless-shell so bfcache is available.

Build `artemis-rum`, install Chromium with `npx playwright install chromium`, then run `npm run test:integration` for a real process and browser test. It covers lost acknowledgements, SIGKILL/reopen, deletion, scopes, CORS and consent. `make rum-test` at the repository root additionally verifies Rust and HTTPS behavior.

The process integration resolves browser network trace IDs to stored Artemis backend spans and checks the parent relationship. Full browser metric parity and compatibility coverage, sampling, source maps, replay and framework integrations remain in the [implementation plan](../../docs/development/rum-session-replay-plan.md). No performance target or production readiness claim is established by these functional tests.
