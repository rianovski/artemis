# Observability › Mobile: Datadog Mobile RUM parity and beyond (plan)

Status: **approved 2026-11-12, done 2026-11-12.** G0 and M0–M5 are done; M6 is done (SDK 0.3.0 and 0.3.1).

The reference is Datadog Mobile RUM as the product owner showed it for SAP SAM 2.0
(Summary, Investigate › Vitals, Explore › RUM Events). The goal is the same
investigation flow on Artemis data, with filters that trace an issue to the users,
sessions, screens, calls and backend traces behind it, and a few things Datadog
cannot do (any attribute the app sets as a filter, journeys, GraphQL errors behind HTTP 200, the backend span of a
failing call, a user lookup that never stores who the user is).

## Where we are

| Area | Datadog | Artemis Insight today |
|---|---|---|
| Numbers | every event counted | **a sample**: the 5,000 newest lines (`maxMobileLines`), so a week of a busy app is undercounted; "Limit reached" says so |
| Global filters | Env, Service, Version, + any attribute | one: application (now hidden on a one-app project) |
| User | facets User Name / Id / Email | hashed `user_id` on sessions (the intake drops name and email), not searchable; `user_role` and attributes the app sets shown only on a session |
| Explorer | Sessions, Views, Actions, Errors, Resources, Long tasks, Vitals; List, Timeseries, Top list, Table, Distribution, Geomap, Funnel, Tree map, Pie; facets with counts | Sessions tab (list + panel + replay), events list in the panel; no facets, no search |
| Session list | date, type, time spent, views, errors, actions, frustration, initial/last view | id, app, version, device, events, crashes, errors, failed calls, frustrations, duration |
| Crash & error | crash-free by version over time, crashes vs non-fatal over time | crash-free (one number), crash groups list |
| Performance | TTID/TTFD cold/warm p75 over time, ANR rate, hang rate (s/hr), refresh rate, memory | startup p50/p95, screen p75, slow/frozen frames, ANRs, freezes, device vitals |
| Traffic | views by version over time, vs previous week | versions table |
| Deployments | per version: sessions, new issues and users, crash rate, TTID/TTFD cold | Releases tab (compared with the version before) |
| Resources | failing and slowest URL path groups, error % and change, impacted sessions, size | Network tab (GraphQL operations, REST routes) |
| Issues | Error Tracking: issue, sessions, count, volume, new, crash badge, status | crash groups with the newest stack (R8 retraced); no status, no "new", no users |
| Vitals | p75 against good/poor bands, change, share of poor events, drill-down | none |
| Beyond Datadog | — | journeys, GraphQL errors behind 200, backend trace link, wireframe replay with masking |

## Principles

- **Rich, but never about one app.** The SDKs, the intake and these pages serve
  many apps. No code, allowlist, label, insight text, default or SDK API names one
  app's business (a dealer, a document type, a printer, a flow). A pilot's need
  becomes a mechanism every app can use (custom attributes, custom events,
  journeys and settings as per-project data), and app-specific values live in
  data, never in code. Insights stay deep: they are computed from those generic
  mechanisms, not from fields one app happens to send.
- **Counted, not sampled.** Totals, rates, percentiles and time series come from
  LogQL metric queries over the whole range (`count_over_time`, `quantile_over_time`
  with `| logfmt`, `sum by (…)`), the same scope selector as today. The line sample
  stays for what needs lines: lists, stacks, a session's events. Every view says
  which it shows.
- **One filter, every view.** A `MobileFilter` (env, version, OS, country, city,
  device type, manufacturer, model, network, carrier, install source, screen,
  user, role, the app's own attributes, plus free text) is validated in Go, turned into LogQL
  pipeline filters by one function, and applied by every Mobile route, as
  `artemis.ParseSearch` already does for logs and traces. The page never sends
  LogQL. The filter lives in the address (`f.mobile`), so a link carries it.
- **Users are known and filterable** (product owner, 2026-11-12). Apps send the
  signed-in user's **id, name and email** as they are (`setUser(id, name, email,
  attributes)`); every view shows them and filters on them (`user.id:`,
  `user.name:`, `user.email:`, exact or by prefix, and free text). Because this is
  personal data: it stays in Artemis's own store (15 days), it is read only through
  Artemis Insight by sessions granted the workspace, core-api never logs it, the
  replay keeps masking typed input, and a project can be switched to **hashed
  ids** by an administrator (for an app whose owner does not allow it). Web RUM
  gets the same: Faro's `setUser({ id, username, email })` is no longer dropped.
- **Issue first.** Every number opens the sessions behind it; every session opens
  its replay at the moment that matters, its calls and their backend traces.
- English UI, design tokens, no hostnames or addresses in the page or its JSON.

## Phases

### G0 Take STAR Workshop out of the product (first, before M0)

**Status 2026-11-12: done.** Artemis Insight: attributes and custom events
instead of dealer/printer/camera, old lines read through `mobileLegacy`, user
name/email on sessions, journeys/R8/hash/remote config as per-project
`mobile_settings`, `ARTEMIS_MOBILE_PUBLIC_URL`. Hub: agent v0.16.6-shadow.4
(`/v1/config`, hashing, user fields kept) on hub chart 1.6.14; `/artemis/mobile/v1/config`
open on insightdev; STAR's journeys and R8 project loaded as its project's data.
SDKs 0.2.0 (Android on the feed, iOS tag `0.2.0`), checked end to end from the
SDKs' own demo apps on an emulator and a simulator against the public intake:
user id/name/email, `custom_<key>` attributes, `custom.*` events, config fetched
and cached with its ETag, an unreachable remote address falling back to the
built-in one, and the kill switch sending nothing (also on the first run).

The STAR Workshop POC put that app's business into generic code. Audit
(2026-11-12) found:

| What | Where today | STAR-specific because |
|---|---|---|
| Dealer | intake keeps `dealer.code`/`dealer.name`; `MobileDealer`, `MobileSession.Dealer`; "Dealers & devices" tab, Dealers table, "Dealer X" on a session; SDK comments and docs | workshops belong to dealers; other apps have sales offices, branches or nothing |
| Printers | intake event `printer.job` (kind `printer`) and `printer.*` fields; `MobilePrinter`; Printers table; insight "printers fail" | STAR prints PKB and receipts |
| Camera | intake event `camera.error` (kind `camera`), `camera.feature`; Camera stat; insight text "Photos of KTP or KPB could not be taken" | STAR photographs KTP/KPB |
| Journeys | `mobileJourneyDefs` in Go keyed by `demo-workshop`: PKB, shipping list, petty cash, cash handover as GraphQL operation names | another app's flows need a code change and a release |
| R8 mapping project | `ARTEMIS_MOBILE_R8_PROJECTS` defaults to `demo-workshop=Team/STAR` | the default names one app |
| Wording | Android SDK comments ("as the workshop sees it", "so a workshop…") | cosmetic |

Made generic:

- **Custom attributes** replace dealer: any `setAttribute(key, value)` is kept by
  the intake under `attr_<key>` (at most 20 keys per event, 128 characters per
  value) and becomes a facet, a filter and a "by attribute" breakdown (sessions,
  users, crash-free, errors, failed calls per value). The Dealers tab becomes
  Devices.
- **Custom events** replace printers and camera: any `custom.<name>` event,
  with an optional `outcome` (`success`/`failure`), `error.type` and
  `duration_ms`, is listed by name with count, failure rate, p95 and its top
  error, and a generic insight fires when an event fails ≥ 10 % over ≥ 5 runs.
  No insight text names an app's documents.
- **Journeys as data**: an administrator defines a project's journeys on Manage
  Observability (name, steps, each step matched by GraphQL operation, screen or
  `journey.step` value), stored in `lab_pm.observability_mobile_journeys`
  (additive table, audit `artemis-mobile-journey`). STAR Workshop's four journeys
  move there as rows, not code.
- **R8 per project**: the git project holding a project's `artemis-r8-mapping`
  artifact is a field of the mobile project in the registry; the env variable
  stays as a fallback with no default.
- **STAR keeps working unchanged** (its branch is not touched): the intake maps
  the old names on the way in (`dealer.code` → `attr_dealer_code`,
  `printer.job` → `custom.printer.job`, `camera.error` → `custom.camera.error`,
  `printer.*`/`camera.*` fields → `attr_*`), and core-api reads old lines already
  stored the same way, so the last 15 days stay visible.
- **User identity** (decided): SDKs 0.2.0 (Android and iOS) add
  `setUser(id, name, email, attributes)` and send them as given (no hashing on
  the device any more); the intake keeps `user.id`, `user.name`,
  `user.email` (mobile and Faro); a project setting "hash user ids" (registry,
  admin, audited) makes the intake hash them on the way in for apps that must not
  store them. STAR Workshop's existing build keeps sending a hash and still works.
  Comments and docs in both SDKs use neutral examples.
- **Remote config and kill switch** (SDK 0.2.0, so later changes need no app
  build). At start and every 15 minutes the SDK reads `GET /mobile/v1/config`
  with its app key (the intake answers from the project's settings, ETag cached;
  the last copy is kept on the device and used offline). An administrator sets per
  project, in Manage Observability, audited (`artemis-mobile-config`): on/off
  (**kill switch**: the SDK stops capturing and sending, already-queued data is
  dropped), session and replay sample rates, replay privacy (text, images,
  touches), which automatic captures run (network, taps, frames, vitals,
  location), ANR/freeze thresholds, first-party hosts for `traceparent`, and the
  batch interval. The app's own `ArtemisConfig` stays the default when no config
  arrives; the server value wins when it does, except that it can only make
  privacy stricter than the app asked. Web RUM gets the same switches through
  the intake (it drops what a disabled app sends).
- **Adjustable intake address** (product owner: public access through
  `intake.example.com`, and the address must be easy to change later):
  - Public path: `https://intake.example.com/artemis/mobile/v1/{logs,traces,replay,config}`
    only (product owner 2026-11-12: insightdev is for mobile apps only; web RUM
    stays on `platform.example.com/rum/v1/collect`), a location on that
    host's reverse proxy forwarding to the hub's `artemis-mobile` (POST, the
    config GET and the CORS preflight only, body limits as on the current edge).
    `platform.example.com/mobile` keeps working for apps already built.
    Checked 2026-11-12: `intake.example.com` is public DNS `103.28.190.42`
    and internal DNS `10.252.129.253` (node-ddvsntr01, ssc 14). Port 443 there
    is the Docker container `nginx_insightdev` (config `/opt/nginx/config/nginx.conf`,
    DigiCert `*.example.com`), which today serves n8n under `/smart-api/`. The
    container already reaches the hub intake directly
    (`10.0.1.13-13:8446`, 405 to a GET), so the change is one upstream and two
    locations in that file, copied from the edge's
    (`/etc/nginx/unified/nginx-locations.conf` on drsecops), with a dated backup,
    `nginx -t` and a reload. That file was edited by someone on 2026-11-11 and a
    `nginx.conf.ip` variant on 2026-11-12, so the edit is made on the current file
    and announced.
    Public path tested from a home connection outside the VPN (2026-11-12): the
    request to `103.28.190.42` reached `nginx_insightdev` and was refused by its
    IP allow lists (`access forbidden by rule`): every location there admits only
    private ranges and Acme's public ranges, `/smart-api/webhook/` only private
    ones. So the route works, and the two `/artemis/` locations must be the
    host's only ones open to every address (`allow all;`, phones on mobile data
    come from any IP), guarded by the app key, POST/OPTIONS only, a rate limit
    and a 2 MB body limit, as on the edge.
    `platform.example.com` has **no public DNS** at all, so apps built with
    it today send nothing from outside the corporate network.
  - **The address moves without a build:** the config answer carries
    `endpoints` (an ordered list). The SDK stores it and sends to the first that
    answers, falling back to the next and finally to the address compiled into
    the app. Moving the intake = add the new address to the project's config,
    wait until the Mobile page shows the apps using it (each batch reports which
    address it came through), then retire the old one.
  - **The compiled address comes from build settings, never source**
    (`artemisEndpoint` in gradle.properties → `BuildConfig`, `ARTEMIS_ENDPOINT` in
    the `.xcconfig` → Info.plist, an env variable for web), so a pipeline can
    change it for the next release without a code change.
  - **Artemis Insight shows the current address from a setting**, not a constant:
    the install guide (`observabilitySetup.ts` `MOBILE_INTAKE`/`RUM_INTAKE`), the
    docs and the config answer read `ARTEMIS_MOBILE_PUBLIC_URL` (via `Secret()`,
    default the insightdev address), so changing it updates every guide at once.
  - Verified from a real phone on mobile data, not only from the office network.
- **What still needs an app build:** a new automatic capture (a new hook in the
  SDK) and an SDK bug fix. The intake address does not (above), as long as an old
  address keeps answering until apps have picked up the new list.


### M0 Counted data and the filter (core-api)

**Status 2026-11-12: done.** `artemis/mobile_query.go` (`ParseMobileSearch`, one
pipeline for every route), `artemis/mobile_counts.go` (`mobile-counts`), `search=` on
`mobile`. Checked live on console-android: the list and the counts agree under the
same filter, a 30-day range says where the store's data begins. Found on real data:
a crash line carries no user or place (the SDK writes it at the next start from the
crash report), so a `user:` or `country:` filter leaves crashes out. The fix belongs
in the SDKs (M6: keep the user and attributes with the crash report).

- `artemis/mobile_query.go`: `MobileFilter` + `Validate` + `pipeline()` (LogQL
  after `| logfmt`; values quoted and length-checked; keys from a fixed list
  mapped to the line's fields, e.g. `version` → `app_version`, `user` → `user_id`).
- Custom attributes (G0) are facets and filter keys like the fixed fields.
- Search syntax `key:value`, `-key:value`, quoted values, free text (line regex),
  reusing `ParseSearch`'s parser.
- `MobileCountsOf`: one batch of metric queries per range: sessions, crash/ANR/
  error/request/failed counts, crash-free and ANR-free sessions (distinct sessions
  via `count by (session_id)`, capped), p50/p75/p95 of app start (cold/warm),
  screen time, request duration, all by step and by version; previous period of
  the same length for every headline number (delta).
- Ranges follow the rest of Observability (logs kept 15 days; longer ranges are
  capped and say so).
- User keys `user.id`, `user.name`, `user.email` (exact or prefix); old lines
  with a hashed id still match a 16-hex value.
- Tests: filter → LogQL golden tests, injection cases, user keys on old (hashed) and new lines.

### M1 Filter bar and facets on every Mobile tab (web)

**Status 2026-11-12: done.** `artemis/mobile_facets.go` (`mobile-facets`): 17 fixed
facets (environment, version, OS and OS version, country, city, device type,
manufacturer, model, network, carrier, install source, screen, user role, name,
email, id) plus up to 12 of the app's own attributes found in the newest 500
lines, each the top 20 values counted in sessions, or in events when Loki refuses
that many series (the facet says which). The page is the explorers' layout: facet
panel (after the content on one column), one search box with autocomplete from the
facets, numbers from `mobile-counts` with the change in points or percent against
the period before, a note saying what is counted and what is a sample. A click on
a version, screen, model, user, attribute value or facet sets that key (a second
click removes it). Datadog's separate Env/Version/OS/Country pickers were not
added: the facet panel holds the same values with counts.
`scripts/observability-mobile-browser-check.mjs` checks it at desktop and phone
width.

- Datadog's bar: Env, Version, OS, Country pickers + "+ Filter" (any facet) +
  search box with the explorers' autocomplete; a **User** field that matches id,
  name or email; facets User Name, User Id, User Email with counts.
- `mobile-facets` route: top values with counts per facet for the current filter
  (device type, model, manufacturer, OS version, country, city, network, carrier,
  install source, screen, role, version, env, and every custom attribute).
- Every tab (Overview, Crashes, Performance, Network, Journeys, Releases, Devices,
  Sessions) reads through the filter; headline numbers show the change
  against the previous period.
- Clicking a value anywhere (a version, a device, a screen, a user, an attribute)
  adds it to the filter.

### M2 Summary like Datadog's (web + core-api)

**Status 2026-11-12: done** (with M5). `artemis/mobile_vitals.go` (`mobile-summary`):
nine vitals counted over the range against bands defined once in Go, traffic per
version, version speed, failing and slowest calls with the period before. The
Overview tab is the Summary with a section rail. Live: 1.6–4.6 s per answer on the
three demo apps.

Section rail: **Crash & Error · Performance · Traffic · Deployments · Resources ·
Recent crashes**.

- Crash-free sessions by version over time (with the target band), crashes vs
  non-fatal errors over time.
- App start: TTID cold/warm p75 over time; TTFD cold/warm (from
  `reportFullyDrawn`); ANR rate, hang rate (frozen seconds per hour of use),
  frame rate (from slow/frozen frames), memory (from vitals), each a tile with a
  sparkline and good/poor colouring.
- Traffic by version: stacked screen views per version, total vs previous period.
- Deployments table: version, sessions, new issues and the users they hit, crash
  rate, TTID cold, TTFD cold; a version opens the Releases comparison.
- Resources: top failing call groups (error %, change, impacted sessions) and
  slowest (average duration, size when the SDK sends it, change), grouped by route
  (ids already replaced) and GraphQL operation.
- Recent crashes: issue, sessions, count, volume bars, New / Crash badges.

### M3 Mobile RUM Explorer (web + core-api)

**Status 2026-11-12: done.** `artemis/mobile_explorer.go` (`mobile-explorer`) and the
Mobile page's Explorer tab. Live on the demo apps: 50–800 ms per answer.

- Event type: Sessions, Views (screens), Actions (taps), Errors, Resources
  (requests), Long tasks (freezes/ANRs), Vitals, Journeys.
- Visualize as List, Timeseries, Top list, Table, Distribution; Geomap by
  country (no coordinates exist); Funnel over screens or journey steps.
- Facet panel with counts (M1's facets) and toggles "Session with replay /
  with backend trace / with crash".
- Session list columns as Datadog's (date, time spent, views, errors, actions,
  frustration, initial and last screen) plus device, network, version and the app's attributes;
  sortable; a row opens the existing session panel.
- Route `mobile-explorer?type&viz&group&measure&search&…`, line sample for lists
  (newest 500, marked as such), metric queries for charts.

### M4 Mobile issues (error tracking for apps)

**Status 2026-11-12: done.** `artemis/mobile_issues.go` (`mobile-issues`, `mobile-issue`):
crash, ANR and error lines are read whole (5,000 per range, `truncated` past that)
and grouped by app, kind, exception type, the message with numbers, ids, addresses
and e-mails taken out, and the innermost frame of the app's own code
(`mobileTopFrame`: deepest `Caused by` on the JVM, below `_sigtramp` on Apple;
platform modules, compiler-made Swift symbols, entry points and unknown addresses
are passed over; when only the SDK's code is there, the SDK's frame names the issue).
People are joined from each session's other lines (a crash line names nobody).
First seen and the version then come from the store's 15 days without the filter;
`new_in` only when that version is the app's newest and the sighting is not the
start of kept history. Status reuses `observability_issue_status` (`mobile:<12 hex>`,
`Service.WithIssueStates`); an issue resolved and seen again reopens with
`regressed_in`. The panel: breakdowns, the app's attributes, people, stack,
breadcrumbs (the session's last 30 events up to it, traces linked), replay opened
10 s before it, backend errors around that time (Error Tracking at ±5 min), samples,
Investigate and Create incident. Monitors `mobile_new_issue` and `mobile_issue_users`
(notifications stay off). Found on its first live run: the SDK's own replay capturer
traps on a view with a non-finite frame (`Capturer.walk`, `Int(…rounded())`), still in
iOS SDK 0.2.0.

- An issue = crash/ANR/error grouped by type, message with numbers and ids
  normalised, and the top application frame (R8-retraced on Android).
- Per issue: first and last seen, versions (and "new in <version>",
  "regressed in <version>" after a resolve), sessions, **users affected**,
  devices/OS, screens, the app's attributes, volume over time.
- Status open / ignored / resolved (reuses `observability_issue_status`, key
  prefixed `mobile:`), guests read only.
- Issue panel: stack (retraced), **breadcrumbs** (the session's last 30 events
  before the crash: screens, taps, calls with status), sample sessions with
  **Replay at crash** (opens the player 10 s before the event), the failing call's
  backend trace and the backend service's errors in the same minutes (APM link).
- "Create incident" and "Investigate" as in Error Tracking.
- Monitors: new issue in the newest version, issue affecting ≥ N users
  (templates only; notifications stay off as in phase 14.4).

### M5 Vitals investigate

**Status 2026-11-12: done.** `mobile-vital?vital=`: the vital per screen and version
(value, the period before, events, poor events and their share) and the 50 newest
sessions with poor events; a session opens with its replay. A screen or version
narrows the whole page.

- TTID and TTFD, cold and warm: p75 against good / needs work / poor bands
  (defaults from Google Play's Android vitals: cold ≥ 5 s, warm ≥ 2 s poor;
  editable per app since 2026-11-12: `vital_bands` in the project's settings), change vs previous period, share and count of poor
  events; each row opens the poor sessions, then their replay.
- Same for screen render time, slow/frozen frames, ANR rate and hang rate, per
  screen and per version.

### M6 SDK 0.2.0 (Android and iOS, separate repos)

Only what the page cannot derive today:

- Response size per request (`http.response.body.size`), for Resources.
- Frame rate per screen (the refresh tiles), memory per screen.
  **Already sent** by 0.1.0 (`http.response.size`, `refresh_rate`, `memory_mb` per screen):
  response size feeds Resources, memory per screen is the memory vital's split; frame rate
  is read from slow and frozen frames.
- Feature flags (`ArtemisMobile.setFeatureFlag(name, value)`) as a facet. **Done
  2026-11-12** (SDK 0.3.0, intake `flag_<name>` in agent `v0.16.7-shadow.1`, hub chart
  1.6.15; search key `flag.<name>`, facets, explorer group, breakdowns).
- iOS: dSYM upload and symbolication (like R8 on Android). **Done 2026-11-12** (SDK 0.3.1
  binary images, artifact `artemis-dsym`, `artemis/mobile_dsym.go`).
- Crash and ANR lines carry the user, place and the app's attributes of the run
  that crashed (stored with the report), so every filter keeps them (found in M0).
  **Done 2026-11-12** (SDK 0.3.0).
- Intake allowlist gets the new fields (hub image, `-shadow.N`).

Session initial/last screen, time spent and frustration are computed server-side
from what the SDKs already send; no SDK change is needed for M0–M5.

## What is better than Datadog when this ships

Any attribute an app sets (a branch, a region, a dealer code) as a filter with no change in Artemis Insight; journeys as funnels; GraphQL errors behind
HTTP 200 counted as failures; each failing call opens its backend trace and the
backend service's errors; replay that never contains pixels; per issue the
named users it hit, with their sessions and replays.

## Open decisions

1. ~~User identity~~ **Decided 2026-11-12:** readable id, name and email,
   filterable (above). Done in G0 so every later phase has them.
2. **Order.** Recommended G0 → M0 → M1 → M4 → M2 → M3 → M5 → M6: counted numbers and
   filters first, then issue tracing (the ask), then the Datadog layout.
3. **Range.** Logs are kept 15 days: "Past 1 week" compared with the week before
   fits (14 days). A 30-day view, or a month against the month before, needs a
   longer Loki retention, ideally for `source="mobile"` only.

4. ~~Intake address~~ **Decided 2026-11-12:** the public intake is
   `intake.example.com` (the product owner's public host), and the address
   must be adjustable (G0, "Adjustable intake address").

## Verification per phase

Go: golden filter → LogQL tests, handler tests, `TestLiveQueries` against a
port-forwarded Loki with the Artemis Insight Android data and the SDK demo apps (a
temporary mobile project and key, removed afterwards; STAR Workshop left the
product on 2026-11-12 and is not used to verify anything). Web: unit
tests for every domain function, `scripts/observability-click-audit.mjs`, a
browser check with intercepted data at 390 px and desktop. CLAUDE.md/AGENTS.md
updated per phase, reported per phase.
