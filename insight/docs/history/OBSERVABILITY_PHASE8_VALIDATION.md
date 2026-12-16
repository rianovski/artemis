# Observability phase 8 validation

Validated on 2026-10-23. Scope: RUM sessions/pages, trace-to-OpenReplay links,
CI Visibility, Network Devices and an explicit incident creation form.

## Functional evidence

- PASS: Go formatting, full vet and test suites, with the same macOS-only
  overlay used in phase 7 for Linux Pdeathsig fields. Production source is
  unchanged by the overlay.
- PASS: isolated PostgreSQL integration for artemis, composition and HTTP
  handlers; race checks for artemis and HTTP handlers. New route tests cover
  authorization, workspace selection and invalid app/session filters.
- PASS: web unit/contract/smoke tests, typecheck and production build;
  npm audit reports zero vulnerabilities. Python: 94 tests passed.
- PASS: read-only live Prometheus/Loki/Tempo queries. The new RUM explorer
  returned 11 records, one session and one page, and session filtering returned
  the same scoped session. This small sample does not establish coverage for
  all deployed browser applications.
- PASS: `apps/web/scripts/observability-phase8-browser-check.mjs`, 34 checks,
  162 intercepted API requests and zero JavaScript exceptions. All API data
  and writes are synthetic; the browser cannot create production incidents.

Browser checks cover session/page/app selection, session timeline and trace
navigation, a valid correlated replay link, CI collection/project/definition
collisions and time/result filters, network source/site/pagination, and
incident context/on-call. They exercise no write before Save, failed-save
draft recovery, busy/duplicate prevention, Escape, Watchdog prefill, permission
restrictions, and connected tabs without an Artemis workspace. Loading, empty
and error states are checked. Layouts at 320, 375, 768, 1024 and 1366 pixels
fit their viewport; the phone incident screenshot was inspected visually.

Local evidence: `/tmp/console-phase8/` (Go, PostgreSQL, race, Python,
audit and live-query logs); browser report/screenshots in its `browser/`
subdirectory. These paths are local validation artifacts, not runtime inputs.

## Antislop delivery gate

Mode: apply during implementation, as selected by the user. Design direction
continues DESIGN.md and phase 7: internal operations workspace for engineers
and leads, ENERGY 2 / RHYTHM 2 / MOTION 2, existing shell and solid reading
surfaces. No new color, gradient, shadow, font or asset is introduced.

| Rule | Evidence |
|---|---|
| R-01, R-07, R-13: gradients, patterns, glow | PASS: none added. |
| R-02, R-15, R-16: copy and actions | PASS: operational labels; Save names the write; sample limits and source scope are explicit. |
| R-03: reflow | PASS: five widths, no page overflow; incident fields stack on phones. |
| R-04, R-22, R-23: icons and assets | PASS: existing controls, no new visual assets or decorative system. |
| R-05, R-14, R-31: composition | PASS: session timeline, pipeline table and incident form follow their different tasks; source controls precede each result. |
| R-06: type | PASS: existing type tokens; identifiers use existing monospace style. |
| R-08, R-24: destinations | PASS: session back, trace, replay, incident and topology actions use implemented destinations; external URLs are allowlisted. |
| R-09, R-11: labels and shapes | PASS: actual pipeline results and existing panel/input/button/chip roles. |
| R-10, R-12: material and elevation | PASS: existing card/control tokens; shared Dialog; no new shadow. |
| R-17, R-38: data | PASS: production reads existing APIs; fixtures live only in the browser script; p75 and duration are explicitly sampled. |
| R-18, R-28: testimonials and FAQ | PASS: neither added. |
| R-19: motion | PASS: no decorative motion; existing refresh lifecycle retained. |
| R-20, R-21, R-29, R-30: identity and palette | PASS: existing Acme workspace shell, table styles and token palette. |
| R-25: contrast | PASS: browser checks text against both existing page-wash extremes at 4.5:1 normal / 3:1 large; controls reuse border tokens. |
| R-26: controls | PASS: session/page, CI filters, source pagination and incident interactions exercised in the browser. |
| R-27: states | PASS: loading/empty/error for new data tabs; incident failures preserve draft, busy fields lock. |
| R-32: accessibility | PASS: shared focus-trapped Dialog, Escape, labelled native inputs, visible focus and 44px phone targets checked. |
| R-33: implementation | PASS: ordinary React/API/Go sources; no runtime test fixtures or schema changes. |
| R-34: theme | PASS: existing application light theme retained. |
| R-35: execution | PASS: browser/build, scoped live reads and integration checks above. |
| R-36: claims | PASS: no unsupported security, compliance or full-parity claim in the UI. |
| R-37: direction | PASS: DESIGN.md direction applied throughout, with the declared dials. |
| Liveliness: all seven checks | PASS: restrained energy, consistent shell/type, each tab's data as focal point, grouped whitespace, existing accent for selection/actions, Acme identity, design read above. |
| C-1: intent | PASS: observed telemetry connects to sessions, builds, devices and explicit incident review. |
| C-2: completeness | PASS: filters, drilldown, external links and incident create/recovery exercised. |
| C-3: content | PASS: only accepted phase-8 features and necessary permission fix. |
| C-4: resilience | PASS: responsive, permission, absent-workspace, empty/error/busy states checked. |
| C-5: evidence | PASS: isolated writes, live reads and limits documented; no full Datadog parity claim. |

## Limits

RUM summarizes at most 2,000 recent records and 300 timeline events. Page
URLs omit query strings, fragments and credentials. Session duration means
first-to-last observed event within the selected range; p75 is a sample
percentile. OpenReplay playback itself was not tested: the app only exposes
an actual correlated URL and the replay service requires its own login.

CI and Network Devices retain PipeMedic and data-source scopes/permissions;
Artemis workspace grants do not grant access to those sources. The CI run
list is capped at 200, while pipeline aggregates use the requested window.
An incident uses the existing assignment rules when no explicit PIC or
catalog on-call is available. No production incident was created by testing.
Alerts/monitors, GlitchTip credentials and lighter agent work remain separate.
