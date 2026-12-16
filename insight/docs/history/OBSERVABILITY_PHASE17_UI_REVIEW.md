# Phase 17 observability UI review

2026-11-16. A separate review pass over the phase 17 web changes, done after
they were implemented, against DESIGN.md and EVALUATION.md.

```text
Scope / acceptance:
  The UI added in phase 17: line of code on stack frames (c2c1a6d), the APM
  tab in Configuration > Observability (a741f3d), Database Monitoring pages
  and the query <-> span link (a19277f, 56c2b10, cac9c89, 0925e57, 6a9fb03,
  2aff817, daeacdb), Uptime Checks with the managed and connected Gatus
  (4533e90), and adding databases from a form (db2d35d, 185ad59).
  Goal: every flow works with mouse and keyboard, reads clearly, fits from
  360 px to 1440 px and at 200 % zoom, and its errors are reachable.

Commit + working tree evaluated:
  Fixes e23487d, 74aca8e, 7bf728c and 8c53e80 (APM restart progress and
  restart all, asked for during the review), on development.

AI tool/model: Claude Code (Opus 5.5), in a review step after implementation.

Environment / fixture:
  DEMO BROWSER, NOT THE REAL BACKEND. Vite dev server on 127.0.0.1 with /api
  proxied to a local mock that serves fixtures (workspaces, databases, query
  metrics, instances, managed databases, query match, uptime checks, Gatus
  sources, agent clusters, APM). Headless Chromium through playwright-core.
  The stack view and the query link were rendered in a throwaway page with
  the real components and demo data; that page was deleted before commit.
  The fixtures carry no real host, user, password or token.

Checks:
  apps/web npm test            -> PASS (99/99)
  apps/web tsc --noEmit        -> PASS
  apps/web npm run build       -> PASS
  services/api go vet + go test ./internal/observability/...  -> PASS
  The same with a disposable local Postgres (integration tests,
  including the restart queue)                                -> PASS
  Dev pipeline 5063 build 1627112 on 8c53e80                  -> PASS

Smoke: 2026-11-16, dev (namespace console-dev), candidate 8c53e80.
  Pods console-api and console-web carry commit 8c53e80.     -> PASS
  Without a session, through a port-forward to the API: GET agent-apm,
  synthetic-checks, managed-databases and POST agent-apm with
  "workloads" answer 401, not 404 or 5xx.                      -> PASS
  The served bundle has the new UI: "Restart all that wait", "Rolling
  out", "Requesting…", "Connect a Gatus", the obs-spin keyframes and
  the lead sort arrow.                                         -> PASS
  API log since the deploy: no error, no missing column.       -> PASS
  Signed in against the real backend                           -> BLOCKED (SSO)

UI:
  Flows: Databases list, instance page, query page, Add database (valid,
  each invalid field, pending, server error, cancel), Manage databases
  (add, remove with confirm, keep), Uptime Checks list and filters, New
  check, Manage checks (connect a Gatus, remove, disconnect with confirm),
  APM tab (namespaces, language override, restart dialog), stack frames
  with and without a commit, the Database Monitoring link on a span
  (traced, exact text, by table, none); APM Restart now and Restart all
  (Requesting… with a spinner, then Restarting…, Queued #n, Rolling
  out, a status line, and the dialog listing what restarts).  -> PASS
  Viewports: 360, 390, 720 (1440 at 200 %), 1024, 1440: no horizontal
  page overflow; dialogs and side panels scroll on a phone.     -> PASS
  Keyboard: dialogs open on the first field, Escape closes and returns
  focus to the trigger; the field that blocks the form gets focus,
  aria-invalid and the error as its description; confirm buttons get
  focus when they appear.                                       -> PASS
  Spacing (computed on every phase 17 table at 1440, 1024 and 390 px):
  the visible content of adjacent cells is at least 16 px apart, nothing
  runs past its cell (clipped text measured at its clip), and right-aligned
  headings end where their numbers end.                         -> PASS
  Contrast (computed): helper text 14.3:1, External Gatus chip 5.6:1,
  failure reasons on a down row 6.5:1 (was 3.8:1).               -> PASS
  Theme: the shell is light only (App sets theme="light").      -> not relevant
```

## Fixed findings

| Where | Finding | Fix |
|---|---|---|
| Every observability dialog | No card: the `.modal-card` base rules were lost when styles were scoped (fd963d3), so dialogs had no background, padding or entry motion. | Base rules, keyframes and reduced motion restored in `scope.css`. |
| Add database | Browser validation bubbles; the error did not say which field, focus stayed on the button, and the TLS checkbox row stretched its input. | `noValidate`; the first blocking field, top-down, gets focus, `aria-invalid` and `aria-describedby`; the error clears when that field changes; checkbox row fixed. |
| Add database | A success toast covered the panel header and focus went back to the page. | A status line in Manage databases; focus moves into the panel. |
| Manage databases | Remove acted at once; Add was only on the page. | Inline confirmation with Keep; Add database in the panel and in its empty state. |
| Instance page | "Client sessions" and "Longest transaction" were shown twice. | Duplicates removed. |
| Charts | Filled charts listed each series twice in the tooltip, with React duplicate-key warnings; series showed as `calls_per_sec`. | Tooltip keeps one entry per series; query charts are named after the chart. |
| Query Metrics, Heaviest queries | Statements pushed the table past 1440 px. | Statement cell clipped to `min(52ch, 24vw)` with the full text on hover. |
| Manage checks | The Connect a Gatus form laid labels, small inputs and help text in one line; Remove and Disconnect acted at once. | Editor layout for side panels, a heading, inline confirmations that say what is lost. |
| Uptime Checks list | 193 px horizontal scroll at 1440 px; the source chip stretched; a down row's first cell stayed white. | Narrower Check and Target columns, chip under the name and wrapping, row tint on the first cell. |
| Uptime Checks list | Failure reasons at 3.8:1 on the red row. | `red-700`, as other red text in tables. |
| Uptime Checks list | A failure reason under a check name ran 21 px into the Type column: the shared `td:first-child { white-space: nowrap }` rule won over the column's own rule. | The column's rule is more specific, so the reason wraps inside its cell. |
| Every sortable Observability table | Right-aligned headings stood 16 px left of their numbers: the hidden sort arrow sat after the text. | On numeric headings the arrow goes before the text (`tableTools.ts`). |
| Uptime Checks list | "External Gatus · lab-gatus" in one chip broke into a two-line blob. | Chip "External Gatus", the Gatus name as text beside or under it; the full label stays in the tooltip. |
| Database Monitoring link on a span | Only the SELECT list was shown (`SELECT o.id, o.status, o.total`), large and bold, with its stats sometimes beside and sometimes under it. | The whole statement on one clipped line, code size, stats always under it. |

## Remaining findings

- The react-toastify toast, top right, covers side panel headers for a few
  seconds. It is the app's global toast, not phase 17 code; the database flow
  no longer uses it, Uptime Checks still does.
- Input placeholders are gray-400 (2.5:1). This is the app-wide input style.
  The placeholders here repeat a default ("Every group", "postgres"), so the
  label still carries the meaning.
- On the APM tab at 720 px, the "Namespaces with APM" checkboxes spread over a
  wide grid. Readable; low priority.

- APM restart: the agent reports a restart that failed in the cluster as
  done (it does not retry). The page then shows Rolling out for that
  workload until it is reloaded, since its pods never change. Telling the
  two apart needs the agent to report the failure.
- Several dev runs of pipeline 5063 can overlap (a push triggers one a few
  minutes later, a manual queue another); the dev lock does not serialize
  them, and on 2026-11-16 one failed with "release: already exists" and
  rolled back the other.

## NOT_RUN / BLOCKED

- BLOCKED: the logged-in UI on dev against the real backend. Sign-in is SSO
  only and no review account exists; a token was not forged with the
  cluster's secret.
- NOT_RUN: a restart through the APM tab on a real cluster (needs a
  signed-in administrator).
- NOT_RUN: an end to end check with a real database (waiting for a DBA or a
  database added from the form), and line of code with a real repository
  token on dev.
- NOT_RUN: screen reader pass (only the accessibility tree and focus order
  were checked).

## Conclusion

Within this scope, verified in a demo browser with fixtures: the flows work,
fit and are keyboard reachable after the fixes. Not verified against the
real backend while signed in. Release: production needs a cherry-pick
release and the user's approval at the production gate.
