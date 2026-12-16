# Observability UI validation

2026-10-23. Mode: antislop during, selected by the user in this chat.
Direction: DESIGN.md, internal shift operations, soft-glass shell and solid
reading surfaces. ENERGY 2 / RHYTHM 2 / MOTION 2. This change reorganizes
existing information and actions; it does not add a new visual identity.

## Decisions and visual review

The previous phone layout put two navigation levels and eight summary cards
before the service list. Wide screens gave categories and individual views
similar weight. The new wide layout gives categories a 168px contextual rail,
expanding only the active category. Compact screens use two labelled native
selectors so every destination can be found without a hidden horizontal row.
The breakpoint is where the rail would leave too little room for the tables.

The view name is the main heading. Workspace and time remain a separate
context bar. Services shows four unboxed RED metrics, followed by the service
list; charts are supporting information below it. The highest error rate
sorts first by default. Namespace/environment sit under each service name,
keeping its numerical columns together. Mobile search/sort opens explicitly,
reducing the distance to the first row. Infrastructure counts remain available
in a disclosure with links to their existing operational views.

The unchanged Acme shell, Inter type, token palette and existing chart system
carry the identity. Selection and focus use the existing accent. No asset,
new color, gradient, shadow, font or decorative motion was added. The Akses
page now remains reachable when there is no discovered/granted workspace.

Desktop and phone screenshots were inspected in both themes with synthetic
service rows. Production data is never fabricated. Screenshots that followed
a desktop-to-phone resize showed a Chrome compositor artifact in the existing
fixed mobile bar; captures after a reload display the correct navigation.
The DOM has one Observability panel. No CSS workaround was added for capture.

## Executed checks

- Web unit/contract/smoke tests, TypeScript check and production build: PASS.
- npm audit at high severity: zero vulnerabilities.
- New `observability-ui-browser-check.mjs`: 15 layout/state checks, zero
  JavaScript exceptions. It opens all 28 destinations on desktop and phone;
  exercises search (including case, namespace/environment and no matches),
  three orderings, service/back, range selection, infrastructure navigation,
  mobile filter open/close, loading/empty/error and Akses without a workspace.
- New-layout checks cover 320, 375, 768, 1024 and 1366px in light/dark, plus
  a 640px zoom-equivalent layout check. Text contrast is computed from rendered
  colors and composited backgrounds; phone targets meet 44px. Search-to-sort
  keyboard focus is visible. Real-device keyboard and browser chrome were not
  exercised by this headless run.
- Phase-7 regression: 46 browser checks, zero JavaScript exceptions.
- Phase-8 regression: 34 browser checks, zero JavaScript exceptions, including
  incident busy/save/error controls and independent source permissions.

All browser API calls and writes are intercepted. They cannot create a
production incident or change production grants. Backend source, schema,
credentials and API contracts are unchanged; CI still runs its normal full
backend/reporting validation. Local reports, logs and screenshots are under
`/tmp/console-ui/`.

## Delivery gate

| Item | Result / evidence |
|---|---|
| R-02, copy | PASS: new labels and explanations use operational language, without new em-dash copy. |
| R-03, mobile | PASS: two selectors replace the desktop rail; filters open on demand; five widths and open/closed controls tested. Tables scroll within their own containers. |
| R-17, statistics | PASS: existing API values only; new sort/filter changes ordering and selection, not numbers. |
| R-18, testimonials | PASS: none. |
| R-23, assets/navigation | PASS: user explicitly requested navigation/hierarchy improvement; no visual assets added. |
| R-24, destinations | PASS: all 28 existing destinations exercised in both navigation layouts. |
| R-25, contrast | PASS: rendered light/dark text contrast checked at AA thresholds; new field borders use the existing control-border role. |
| R-26, controls | PASS: navigation, search, sort, disclosure links, range and mobile controls exercised. |
| R-27, states | PASS: loading, empty, no-match and error states; empty workspace access remains usable. |
| R-28, FAQ | PASS: none. |
| R-32, keyboard | PASS: native controls and visible accent outline; search-to-sort Tab tested; existing incident Dialog regression passes. |
| R-33, implementation | PASS: source React/CSS; no runtime patch script or test fixture in the app. |
| R-34, themes | PASS: light and dark at all five widths. |
| R-35, execution | PASS: built and exercised with recorded acceptance/regression checks; real-device limitation stated above. |
| R-36, claims | PASS: no new compliance/security/performance claim. |
| R-37, direction | PASS: existing DESIGN.md, dials and decision rationale above. |
| R-38, content | PASS: existing telemetry in production, explicitly synthetic data only in tests/screenshots. |
| R-01, gradients | PASS: no new gradient. |
| R-04, icons | PASS: no new icon system or decoration. |
| R-06, typography | PASS: existing Inter for dense operational data, no new typeface. |
| R-07, patterns | PASS: none added. |
| R-08, arrows | PASS: existing back action retained; no decorative arrows. |
| R-09, badges | PASS: no new capsule or eyebrow badge. Breadcrumb communicates location. |
| R-10, glass | PASS: existing shell retained, no additional blur surface. |
| R-12, elevation | PASS: no new shadow; summary cards replaced with unboxed metrics. |
| R-13, glow | PASS: only existing focus treatment; no decorative glow. |
| R-14, repeated cards | PASS: statistics no longer compete as eight equally weighted cards; table leads. |
| R-19, motion | PASS: no decorative animation; existing control transitions. |
| R-22, illustrations | PASS: none. |
| Liveliness, all seven | PASS: declared dials; calm operational density; service list focal point; contextual spacing; accent for current location/actions; Acme shell/type identity; design read declared above. |
| C-1, intent | PASS: each layout choice reduces competing information or improves finding an action. |
| C-2, completeness | PASS: destinations, filters and disclosure links work in recorded interactions. |
| C-3, content | PASS: information order follows service triage, with trends below the actionable list. |
| C-4, resilience | PASS: both themes, five widths, keyboard focus and data/permission regressions exercised. |
| C-5, evidence | PASS: no production numbers invented; test and device limitations stated. |
| R-05, composition | PASS: navigation, context, metrics, list and supporting trends have separate roles. |
| R-11, shapes | PASS: existing radius tokens; navigation is no longer a row of equal pills. |
| R-15, actions | PASS: explicit labels such as Cari dan urutkan and Lihat containers. |
| R-16, language | PASS: no marketing copy. |
| R-20, identity | PASS: existing Artemis Insight shell and table-first workflow. |
| R-21, theme choice | PASS: existing light default and dark preference retained. |
| R-29, palette | PASS: existing tokens only. |
| R-30, originality | PASS: built around this app's shell and operational content. |
| R-31, rationale | PASS: every major arrangement is explained above. |
