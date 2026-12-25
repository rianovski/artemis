# Changelog

Releases before 0.21.0 are described in the commit history.

## 0.24.0

- Threat detection runs on Linux VMs and bare-metal hosts too, with
  `ARTEMIS_RUNTIME=native`. Until now the agent watched their processes but
  checked none. An administrator's shells, tools and new programs are not
  reported there.
- New threat rules: a command run by a web server (TD-010), a file with
  passwords or keys read by a command (TD-011) and a scan of private addresses
  (TD-012, where network flows are on). Arguments are checked on the machine
  and never sent.
- New threat rule: a script (PHP, JSP, ASP) the web server itself wrote into a
  folder it serves (TD-013), on Linux with `ARTEMIS_RUNTIME=native`. The
  folders are the usual ones and those the nginx, Apache, Tomcat and JBoss
  settings name; `ARTEMIS_WEB_FOLDERS=/srv/a,/srv/b` adds others and `off`
  turns the rule off. Only the file's path is sent. Needs a kernel with
  `openat2` (5.6 or newer); an older one logs a warning and leaves it out.
- "Shell started by an application" (TD-002) remembers which program started
  which shell. Until now it stayed quiet when the container's entrypoint had
  run the same shell. After the update these pairs are learned for the usual
  7 days first.
- Windows hosts send their security events: failed logins, Remote Desktop
  logins, new accounts and administrators, new services, cleared logs, and
  what Defender found or that it was switched off. Each is one line with fixed
  fields (`event=login_failed user=… ip=…`), the same in every language of
  Windows. `ARTEMIS_SECURITY_EVENTS=off` leaves them out. New accounts and
  group changes need Windows' "Account Management" auditing, which is on by
  default.
- SAP application servers send their Security Audit Log: logins and refused
  logins, new users and authorizations, tables read directly, values changed in
  the debugger, and changes to the audit itself. Each is one line with fixed
  fields (`event=sap_logon_failed user=… ip=…`); started transactions and
  function calls are left out. The files under `/usr/sap/<SID>/<instance>/log`
  are found by themselves, on Linux and Windows. `ARTEMIS_SAP_AUDIT=off` turns
  this off and `ARTEMIS_SAP_AUDIT=/srv/a,/srv/b` adds folders. What SAP records
  is set in SAP (transaction RSAU_CONFIG or SM19).
- Update Artemis Insight first: an older one drops the hosts' signals and shows
  the new rules without an explanation.
- Alloy 1.22.1 in the chart and the VM modules (was 1.20.1), which can use an
  agent's post-quantum certificate. Mirror the new image before upgrading. With
  `agent.rust.enabled=false`, PostgreSQL instances get a new `server_id` and
  show up as new ones in Artemis Insight: Alloy computes it differently now.

## 0.23.0

- Agent certificates can be post-quantum: `ARTEMIS_IDENTITY=ml-dsa-65` enrolls
  with an ML-DSA-65 key. Off by default, and only for a hub that is ready for
  it: see [docs/identity.md](docs/identity.md).
- Database monitoring: PostgreSQL with `verify-full` or `verify-ca` sends
  again. Since the TLS options were split it connected, then failed.
- Database monitoring: an instance sends each database's 50 heaviest
  statements and then every one that ran in the last day, 2000 at most, so a
  trace finds its query. Statements of the monitoring user and of the cloud
  provider's own users no longer take places. Texts are sent every 15 minutes.
- Hub control: applies the rules for older traces set in Artemis Insight
  (platform versions after 0.2.212), and a store that is down no longer keeps
  the others from their settings.

## 0.22.0

Security:

- Passwords of databases added in Artemis Insight are sealed with P-256 and
  ML-KEM-768 together, so a sealed password recorded today stays closed to a
  later quantum computer. The certificate renewal adds the ML-KEM key to
  `collector.key` within a day; no `helm upgrade` is needed. Certificates
  issued by hand keep P-256 alone.

Passwords saved before stay as they are until they are entered again. Going
back to an older agent, passwords saved since must be entered again.

Update Artemis Insight first or after; until both are updated, passwords are
sealed with P-256 alone.

## 0.21.0

Security:

- Update serde_json and url to versions with security fixes.
- Bound the size of requests, the number of connections and the telemetry
  queued in memory.
- Offer the hybrid post-quantum key exchange X25519MLKEM768 first, and X25519
  to servers without it.
- Releases are signed, and an update is installed only with a valid signature
  (README, "Signed releases").
- The SQL Server driver uses a current TLS library.

Databases:

- A database added in Artemis Insight can be verified against a private CA
  pasted in the form (Amazon RDS, a company CA).
- **Changed:** a PostgreSQL DSN with `sslmode=require` encrypts without
  verifying the server's certificate, as libpq does. Use `verify-full` in DSNs
  that relied on the old check, with `ca_env` when the CA is private.

Update Artemis Insight before the agents: an older one neither passes on
signatures nor has the CA field. Images and host packages are published on
`ghcr.io/rianovski`.
