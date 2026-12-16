# Observability phase 7 validation

Validated on 2026-10-23. Scope: Metrics Explorer, dashboard editing and
widgets, log patterns/analytics, trace analytics and live logs. Existing
Observability features and the application shell retain their design.

## Functional checks

- PASS: full Go suite and vet, using a local macOS overlay that removes only
  the Linux-only Pdeathsig fields from two orchestration files. No production
  source was changed for this compatibility step. `gofmt -l .` is empty.
- PASS: disposable PostgreSQL integration for artemis, composition and HTTP
  handlers. Dashboard create/update/read/delete survives database round trips;
  the same ID cannot be read, updated or deleted from another workspace.
  Composition checks include every new route family.
- PASS: artemis and HTTP packages pass the race detector. An existing profiler
  test fake's unguarded append was corrected; runtime profiler code is unchanged.
- PASS: web tests, TypeScript check, production build and npm audit at high
  severity. Audit reports zero vulnerabilities with the existing lockfile.
- PASS: pytest, 94 tests. The dashboard migration matches the SQL adapter's
  schema and is appended after the service catalog migration.
- PASS: read-only queries against real Prometheus, Loki and Tempo via local
  port forwards. Discovery returned 1,393 metrics across APM, project, pod
  and node scopes. Memory, histogram p95, node load, synthetic duration,
  patterns, log analytics, live logs and trace count/error/p95 queries worked.
- PASS: browser script `apps/web/scripts/observability-browser-check.mjs`:
  46 layout/state checks, 224 intercepted API requests, zero JavaScript
  exceptions. All browser data is synthetic; writes affect an in-memory fixture.
  No browser request reaches a production API.

The browser run covers metric search, aggregation, functions, grouping,
filter label/operator/value/removal, all three chart types, workspace reset,
dashboard create/reload/edit/cancel/delete, widget add/edit/remove, save
failure recovery and busy controls. Staff/guest/leader controls match the
server permissions. It also covers all log groupings, trace grouping and
measure changes, the visible 24-hour cap, live-log polling, loading/empty/error
states, and keyboard selection with visible focus. The UI was checked at
320, 375, 768, 1024 and 1366 pixels. Screenshots were inspected at phone width.

Browser output and screenshots: `/tmp/console-phase7/browser/`.
Go, PostgreSQL, web, audit, pytest and live-query logs:
`/tmp/console-phase7/`. These are local validation artifacts.

## Antislop delivery gate

Design read: internal operations workspace for shift engineers and leads;
the existing glass shell and solid reading areas, ENERGY 2 / RHYTHM 2 /
MOTION 2. New controls and charts use the existing design tokens and chart
components. No new asset, palette, gradient, shadow or font is introduced.

| Item | Result and evidence |
|---|---|
| R-02, copy | PASS: new Explore UI uses natural operational labels and N/A for missing numbers; no em dash in its copy. |
| R-03, reflow | PASS: 46 browser checks include five widths; no page overflow. Phone controls in the builder/editor/dashboard actions meet 44px targets. |
| R-17, statistics | PASS: production values come from scoped query results; browser fixtures are explicitly synthetic. |
| R-18, testimonials | PASS: none added. |
| R-23, assets/navigation | PASS: no assets added; Metrics/Logs/APM tabs implement the accepted phase-7 features. |
| R-24, destinations | PASS: new tabs render implemented views; dashboard back/open actions were exercised. |
| R-25, contrast | PASS: browser checks composite text against the two page-wash extremes, requiring 4.5:1 for normal text and 3:1 for large text. Fields reuse the existing control-border token. |
| R-26, controls | PASS: the recorded browser run exercises query controls, widget types, dashboard writes/cancel and analytics/live controls. |
| R-27, states | PASS: loading, empty and error responses were exercised for each new data tab; failed saves preserve drafts. |
| R-28, FAQ | PASS: no FAQ added. |
| R-32, keyboard | PASS: search-to-picker Tab, native list selection and visible focus tested; new selects have explicit accessible names. No custom modal introduced. |
| R-33, implementation | PASS: views, API client, handler, store and migration are ordinary source files; the browser script only intercepts API requests. |
| R-34, themes | PASS: this module follows the application's existing light theme; no theme control added. |
| R-35, execution | PASS: build, browser interactions, real read queries and disposable database tests recorded above. |
| R-36, claims | PASS: no security/compliance/performance claim added to the product. |
| R-37, direction | PASS: existing DESIGN.md direction applied with the dials declared above. |
| R-38, fabricated content | PASS: production screens read actual API responses; test fixtures stay in a script outside the app. |
| R-01, gradients | PASS: no new gradient or glow. |
| R-04, icons | PASS: no new icon system or decorative icon. |
| R-06, typography | PASS: existing type and chart components; monospace only for metric names and log patterns. |
| R-07, patterns | PASS: no decorative background pattern. |
| R-08, arrows | PASS: the dashboard back arrow indicates its actual return action. |
| R-09, badges | PASS: chips identify actual widget type or log severity. |
| R-10, glass | PASS: existing shell material retained; builder/editor reading surfaces use the card token. |
| R-12, elevation | PASS: no new shadow or elevation role. |
| R-13, glow | PASS: no glow added. |
| R-14, repeated cards | PASS: repeated dashboard widgets represent comparable metric panels; line/stat/toplist shapes follow the selected data view. |
| R-19, motion | PASS: no decorative motion; charts reuse nonanimated TimeChart and polling runs only during live mode. |
| R-22, illustrations | PASS: no illustration added. |
| Liveliness, dials | PASS: ENERGY 2 / RHYTHM 2 / MOTION 2 follows existing design direction. |
| Liveliness, consistency | PASS: restrained controls and flat data surfaces inside the existing workspace; no extra animation. |
| Liveliness, focal point | PASS: query result, dashboard widgets or analytics table leads each tab. |
| Liveliness, whitespace | PASS: builder, result and editing actions have distinct groups; narrow layouts stack. |
| Liveliness, accent | PASS: existing accent marks selection and the save/apply action. |
| Liveliness, identity | PASS: the existing Acme-blue workspace shell, type and operational table style are retained. |
| Liveliness, design read | PASS: audience, language and dials declared before UI edits. |
| C-1, intent | PASS: builder produces validated queries; widgets reuse those specifications. |
| C-2, completeness | PASS: dashboard CRUD, filters and visualizations work in recorded interactions. |
| C-3, content | PASS: only the accepted metrics/logs/traces feature groups added. |
| C-4, resilience | PASS: responsive, keyboard, busy/error and permission states exercised. |
| C-5, evidence | PASS: real read queries and isolated database tests support functionality; no claim of full Datadog parity. |
| R-05, composition | PASS: query builder, pattern table and dashboard editor follow their different tasks. |
| R-11, shape | PASS: existing panel/input/button/chip roles retained. |
| R-15, actions | PASS: labels name the operation: save, delete, apply, edit widget. |
| R-16, language | PASS: no marketing language added. |
| R-20, identity | PASS: views extend the existing operational workspace and its navigation. |
| R-21, theme choice | PASS: no new default theme introduced. |
| R-29, palette | PASS: all new styles use existing tokens; chart colors come from the shared component. |
| R-30, originality | PASS: the implementation reuses this application's shell and controls. |
| R-31, rationale | PASS: query choices left, aggregation/grouping right, result below; mobile stacks controls to retain usable width. |

## Limits and rollout

This completes phase 7, not all Datadog capabilities. Patterns summarize a
bounded recent sample. Trace analytics offers ten approved groupings and
six measures and caps longer periods at 24 hours. Live logs poll rather
than stream. Dashboard visibility follows workspace grants, and the number
widget explicitly sums current groups. Alerts, GlitchTip integration,
phase-8 features and agent-size work remain separate.

No production database, credentials, workflow or deployment was changed by
this continuation. Deploying the branch will apply the additive dashboard
table/index migration through the normal pipeline.
