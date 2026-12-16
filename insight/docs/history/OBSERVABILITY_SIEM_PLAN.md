# Observability › SIEM: plan

Status: **approved 2026-11-10; S0 shipped 2026-11-10** (signals and triage from the agents' threat detections); **S1 shipped to development 2026-12-15** (detection engine, 17 built-in rules, Detection rules page with custom rules; see "S1 as built"). Decision 1 as proposed: signals only under `observability:siem`. S2–S4 not started; each phase is reported on its own.

## Goal

Datadog Cloud SIEM's shape inside Observability's Security group: detection rules
run continuously over what the Artemis Sensors already send, each hit becomes a
**security signal** someone triages, every signal says *what happened, why it
matters, what to check and how to contain it*, and links to the pod, workload,
node, image and CVE involved, the same as the rest of the menu.

## What there is to detect on (measured 2026-11-10, 24 hours, 8 clusters)

| Source | Volume | What it gives |
|---|---|---|
| Pod logs (Loki, `cluster/project/namespace/pod`) | ~76 M lines | application auth failures, errors, admin actions as apps log them |
| Process starts (`source="tetragon"`, agent runtime capture) | ~4.3 M events | every binary started in a pod: shells, package managers, network tools, miners |
| Threat signals (`source="artemis-threat"`, rules TD-001..009) | ~250 | the agent's own runtime detections after its 7-day learning |
| Image inventory (`source="artemis-sbom"`) + CVE store | ~3 k | packages per image, matched to OSV/NVD, EPSS, CISA KEV |
| Kubernetes events (exporter, lab-k3s only) | low | pod exec, failures, scheduling |
| Posture (agent cluster scan) | metrics | risky workload settings, RBAC, network policies |

**Missing today, and what a SIEM leans on most:** Kubernetes API audit log (who
did `exec`, read a Secret, changed RBAC), cloud audit (Azure Activity Log, AWS
CloudTrail), identity sign-ins (Entra ID), node logins (sshd/journald). Phase S2
adds them.

## Design

- **Detection runs in core-api**, like the monitors (`MonitorRunner`): every
  minute, each enabled rule runs a LogQL or PromQL query **built by Go** from the
  rule's fields (source, conditions in the explorers' `key:value` syntax, group-by,
  threshold, window). The page never sends a query language, so the workspace
  scope can never be dropped.
- **Rule types:** *threshold* (N matches per group in a window: 20 failed logins
  per user in 5 min), *new value* (a binary or user never seen in this workload
  in 7 days), *sequence* (a shell, then a network tool, then an outbound
  connection in one pod within 10 min), *correlation* (a threat signal on a
  workload whose image has a KEV CVE).
- **Signals** (`lab_pm.siem_signals`): one per rule × group, deduplicated
  while it keeps firing, with severity, MITRE ATT&CK tactic and technique, first
  and last seen, match count, the entities involved and up to 20 matched lines
  (redacted, as the logs page already does). Status open / under review /
  closed (true positive, false positive, benign), assignee, notes; every change
  an `audit_events` row (`observability-siem`).
- **Suppressions**: per rule and entity, with a reason and an expiry of at most
  a year, audited, like accepted security findings today.
- **Out-of-the-box rules** shipped as data, disabled or enabled per workspace;
  administrators and leaders add custom rules.
- **Access**: opt-in permission `observability:siem` on top of the workspace
  grant. The page is English like the rest of Observability.

## Phases

**S0 Signals and triage.** SIEM views under Security: Signals (list, facets by
severity / tactic / rule / workspace / status, trend), signal side panel
(what, why, evidence lines, timeline, linked entities, MITRE, steps, related
signals on the same entities), triage and assignment, "Create incident" into
Incident Management. Fed first by the existing threat signals, so it is useful
on day one.

**S1 Detection engine and the first 25 rules** on sources that exist today:
- *Execution*: shell in a container, package manager in a running pod, binary
  run from `/tmp` or memory, `curl|wget … | sh`, crypto-miner names and pools,
  `kubectl`/`helm` inside a pod, a binary new to the workload.
- *Credential access / brute force*: bursts of failed logins in application
  logs (common log shapes for Spring, Node, Go, nginx, Keycloak), one user failing
  across many pods, success after many failures.
- *Discovery / lateral movement*: `nmap`, `nc`, `socat`, reading service-account
  tokens, reaching the Kubernetes API from an application pod.
- *Impact*: pods OOM-killed in a burst after a new binary, mass deletes in logs.
- *Exposure correlation*: a runtime signal on a workload carrying a KEV or
  EPSS ≥ 10 % CVE raises its severity.
Rule editor with "test on the last 24 hours" (how often it would have fired, with
samples) before saving.

**S1 as built (2026-12-15).** Code: `artemis/siem_rules.go` (sources and
rules as data), `siem_engine.go` (how each kind reads), `siem_rule_runner.go`
(runner, rules page, rule test), `siem_rules_store.go` (tables);
`httpapi/observability_siem_rules.go`; web `ObservabilitySiemRules.tsx`.
- *Runner*: its own lease (74210301; 74210101-74210103 are also the Artemis Insight
  scheduler's), every minute, a cursor per rule (`rule:<id>` in
  `observability_siem_cursor`), windows of 5 to 60 minutes read once each
  (signals and cursor in one transaction), at most 6 windows a pass, 6 hours of
  catch-up. Every read is a background read (slots, pauses while the hub is
  overloaded). A rule failing 3 times in a row waits 5 minutes, doubling to an
  hour; the page shows it as Paused with the error.
- *Kinds*: threshold (LogQL `count_over_time` by workload, host or database
  server), new value (logfmt field or line pattern; learns the 7 days before its
  first run in one go, then a host or server seen for the first time learns for 7
  days before it reports), sequence (SSH login after repeated failures from one
  address), correlation (over the agents' detections and what is known of the
  workload), change (posture checks failing now and not in the 24 hours before,
  only in namespaces and clusters watched 24 hours ago; generated names such as
  `crb-<hex>` join one signal).
- *Built-in rules (17)*: SE-001..004 correlations (several techniques on one
  workload; one detection on 3+ workloads, a signal per workload without other
  namespaces' names; detection on a KEV workload; detection on a workload
  reachable from the internet or an ingress), SP-001..003 posture changes
  (privileged workload, cluster-wide admin access, anonymous access), SH-001..006
  host logs (SSH password guessing, login after failures, root SSH login, local
  account or admin group change, new account over SSH, new account using sudo),
  SD-001 new database user, SA-001..003 application logs (burst of failed
  logins, attack payloads in request lines, scanner probing; **off by default**,
  a workspace turns them on, they read only its applications).
- *Host lines*: the journal keeps a message without `sshd[pid]:` (the unit is
  the `service_name` label), syslog files keep both, so the host rules match the
  message (address and port for sshd, `new user: name=` for useradd). On
  2026-12-15 one VM sent host logs (rups-dev, RHEL: journal and
  `/var/log/messages`) and had no SSH lines in 24 hours; on RHEL sshd also
  writes `/var/log/secure`, which the agent reads only when `ARTEMIS_LOG_FILES`
  names it. New local users and groups count only with ID 0 or 1000 and up, so a
  package creating its system account is not a signal.
- *Left out, measured*: exec rules over `tetragon` (the agent's TD rules already
  cover them, and the lines carry no parent or arguments); Windows rules (the
  hub receives only error and warning events from the System and Application
  channels, no 7045 or Security log).
- *Custom rules*: administrators and leaders, threshold kind over application
  logs, container programs, host logs, Docker on hosts, Windows events or
  database sessions, written in the Log Explorer's search syntax; at most 50 per
  workspace; "Test" counts the last 24 hours (1 hour for application logs) with
  a 25 s limit. Rule and on/off changes are `audit_events` rows
  (`observability-siem`).
- *Visibility*: a signal without a namespace (hosts, cluster-wide objects) is
  shown to the workspaces of its cluster, as cluster findings are on Security.
- *Measured on the hub before turning on* (2026-12-15, every cluster): each
  rule's window read takes 0.2–3 s; the one-off database learning reads 7 days in
  7 reads of about 6 s.

**S2 New sources** (each needs a decision below; none is collected silently):
- Kubernetes API audit log: AKS diagnostic setting to a Log Analytics workspace
  or Event Hub read by the hub; k3s an audit policy file. Detects exec, Secret
  reads, RBAC and admission changes, anonymous access.
- Azure Activity Log through the read-only service principal Observability
  already uses (Reader is enough): role assignments, Key Vault and network
  security group changes, deletes.
- AWS CloudTrail `LookupEvents` with the other payer key, if it may.
- Entra ID sign-ins (Graph `AuditLog.Read.All`): impossible travel, MFA
  fatigue, sign-ins from new countries.
- Node logins: the agent reads sshd from journald with a memory bound (agent
  release, auto-rolls to every cluster, so canary first).

**S3 Investigation.** Entity risk (signals per workload, user, node over 30
days), a process tree for a pod around a signal, a security overview dashboard
(signals by tactic over time, top rules, mean time to triage), and saved
investigations in Notebooks.

**S4 Notifications.** Signals at or above a chosen severity to a Teams channel
through an n8n workflow, as other alerts do, each sent once with a link back.
Monitors still notify nobody today, so this would be the first.

## Limits said on the page

Logs are kept 15 days in the hub, so rules look back at most that far; signals
are kept a year in Postgres. Pod logs come only from what applications write:
an app that does not log failed logins cannot be checked for brute force.
Detections are rules, not a model: every signal names the rule and the lines
that matched.

## Decisions for the product owner

1. **Who sees what.** A SIEM must show usernames and source IP addresses, which
   the rest of the app hides on purpose. Proposal: shown only to sessions with
   `observability:siem`, never in other views or AIRA.
2. **Which new sources in S2**, each with its own access request: Kubernetes
   audit, Azure Activity Log, CloudTrail, Entra sign-ins, node logins.
3. **Notifications (S4)**: which Teams channel, and from which severity.
4. **Order**: S0 → S1 first (useful with today's data), S2 sources one at a time.
