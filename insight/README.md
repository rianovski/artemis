# Artemis Insight

The web app for the Artemis observability stack: one place to see
metrics, logs, traces, profiles, mobile and browser RUM, security signals and
databases, and to manage the Artemis Sensors, hub, workspaces and who can see
what.

- **Monitoring**: the observability views (services, APM, logs, traces,
  infrastructure, mobile, RUM, session replay, SLOs, monitors, security, …).
- **Manage** (administrators): setup guides, workspaces and their
  applications, team access, agents, hosts and the hub.
- **Users & Teams** (administrators): who can sign in, their role, and the
  teams workspaces are shared with.
- **AI assistants**: Claude, Cursor, VS Code and other MCP clients can ask about
  issues, services, logs, traces and metrics ([below](#ai-assistants-mcp)).
- **Sign-in**: username and password, single sign-on over OIDC, or both.

## Layout

| Folder | What it is |
| --- | --- |
| `api/` | Go server (`cmd/artemis-insight`): sign-in, users and teams (`internal/auth`), the observability API (`internal/observability`), the MCP endpoint (`internal/mcpserver`), and it serves the built web |
| `web/` | React + Vite app: the shell, sign-in and admin pages (`src/app`) and the observability views (`src/observability`) |

## Run it

With Docker:

```bash
cp .env.example .env    # fill in POSTGRES_PASSWORD, ARTEMIS_ADMIN_PASSWORD, ARTEMIS_ENCRYPTION_KEY
docker compose up --build
```

Then open http://localhost:8080 and sign in as the administrator from `.env`.

Without Docker (Go 1.27, Node 22, a Postgres you can reach):

```bash
cd web && npm ci && npm run build && cd ..
cd api
ARTEMIS_DATABASE_URL='postgres://insight:…@localhost:5432/insight?sslmode=disable' \
ARTEMIS_PUBLIC_URL=http://localhost:8080 \
ARTEMIS_ADMIN_USERNAME=admin ARTEMIS_ADMIN_PASSWORD='…' \
ARTEMIS_ENCRYPTION_KEY="$(openssl rand -base64 32)" \
ARTEMIS_WEB_DIR=../web/dist \
go run ./cmd/artemis-insight
```

For web work, `npm run dev` in `web/` serves on :5173 and sends `/api` to the
server (`ARTEMIS_API`, default http://localhost:8080).

## Settings

| Variable | Meaning |
| --- | --- |
| `ARTEMIS_DATABASE_URL` | Postgres URL (required). Schemas `insight` and `observability` are created on start |
| `ARTEMIS_LISTEN` | Listen address, default `:8080` |
| `ARTEMIS_PUBLIC_URL` | The address people open; cookies are `Secure` when it is https |
| `ARTEMIS_WEB_DIR` | Folder of the built web (`web/dist`); the image sets it |
| `ARTEMIS_ENCRYPTION_KEY` | 32 bytes, base64: encrypts stored secrets (Azure principals, DB monitoring passwords) |
| `ARTEMIS_ADMIN_USERNAME`, `ARTEMIS_ADMIN_PASSWORD` | The first administrator, made only while no user exists |
| `ARTEMIS_SESSION_HOURS` | Session length, default 12 |
| `ARTEMIS_PASSWORD_LOGIN` | `false` to allow single sign-on only |
| `ARTEMIS_MCP` | `false` turns off access for AI assistants, whatever tokens exist |
| `ARTEMIS_OIDC_ISSUER`, `_CLIENT_ID`, `_CLIENT_SECRET` | Single sign-on; the redirect URI is `<ARTEMIS_PUBLIC_URL>/api/auth/oidc/callback` |
| `ARTEMIS_OIDC_NAME`, `_SCOPES`, `_ADMIN_EMAILS`, `_DEFAULT_ROLE`, `_AUTO_CREATE` | Button label, scopes, who becomes administrator, the role of new users, and whether unknown people get an account (`false`: only users made here, linked by email) |
| `ARTEMIS_QUERY_URL`, `ARTEMIS_QUERY_CLIENT_CERT`, `ARTEMIS_QUERY_CLIENT_KEY` | The hub's PromQL route and its mTLS client pair |
| `ARTEMIS_SPAN_ROLLUP` | `true` once the hub evaluates `artemis-apm-rollup.yml` and `artemis-apm-rollup-1h.yml` (in `platform/tests/hub-corpus/vmalert`) with their history filled in: latency is read from them |
| `ARTEMIS_SERVICE_ROLLUPS_SINCE` | With `ARTEMIS_SPAN_ROLLUP`: the time (`2026-12-23T00:00:00Z`) since which the hub also evaluates `artemis-apm-rollup-service.yml`, `artemis-apm-rollup-calls.yml`, `artemis-apm-rollup-calls-1h.yml` and `artemis-days-1h.yml` from the same folder. Pages of days are much faster for the time they cover; earlier times, and all of them while this is unset, are read from the raw series |
| `ARTEMIS_OBSERVABILITY_CONTROL_PLANE` | On by default: agents enroll here and the hub reads its settings here. `false` on a second, read-only instance |
| `ARTEMIS_ENROLL_CA_CERT`, `ARTEMIS_ENROLL_CA_KEY`, `ARTEMIS_ENROLL_ROOT_CA`, `ARTEMIS_ENROLL_TRUST_BUNDLE` | The CA agents enroll against (each may be `<NAME>_FILE`); without them enrollment answers 503 |
| `ARTEMIS_ENROLL_ML_DSA` | `on` lets agents enroll for post-quantum (ML-DSA-65) certificates. Only for a hub edge that verifies them: see `sensor/docs/identity.md` |
| `ARTEMIS_HUB_CONTROL_KEY` | Key the hub's controller uses |
| `ARTEMIS_SOURCE_HOSTS`, `ARTEMIS_SOURCE_TOKEN` | Git hosts stack frames may link to (`host`, or `host:port` when it is not 443), and a read-only token to show the code |
| `ARTEMIS_GATUS_URLS`, `ARTEMIS_SYNTHETICS_ALLOWED_HOSTS` | Uptime checks |
| `OBSERVABILITY_AZURE_*` | Azure Monitor reader (optional) |
| `OBSERVABILITY_NOTIFY_ENABLED` | Exactly `true` lets this server send monitor alerts ([below](#alerts)). Off by default |
| `ARTEMIS_SMTP_HOST`, `_PORT`, `_USERNAME`, `_PASSWORD` (or `_PASSWORD_FILE`), `_FROM`, `_TLS` | Mail relay for alerts by email. `_TLS` is `starttls` (default, port 587), `tls` (465) or `none` (25, no sign-in) |
| `OBSERVABILITY_NOTIFY_WEBHOOK_URL`, `OBSERVABILITY_NOTIFY_WEBHOOK_SECRET` | The webhook that passes alerts on to Microsoft Teams group chats, and the secret it expects in `X-Artemis-Integration-Secret` (each may be `<NAME>_FILE`) |

## Roles

| Role | Sees | Can change |
| --- | --- | --- |
| Administrator | Every workspace | Everything: Manage, Users & Teams |
| Operator | Workspaces shared with their teams, or with them | Dashboards, monitors, saved views, notebooks and issue triage there |
| Viewer | Workspaces shared with their teams, or with them | Nothing |

A workspace is shared with a team under Manage › Workspaces › Team access; a
single application can also be opened to more people with its *Manage
permissions* button.

## Alerts

Monitors are checked every minute. Their alerts are sent only when both locks
are open: `OBSERVABILITY_NOTIFY_ENABLED=true` on the server, and the switch an
administrator turns on under Monitors › Notifications. Until then alerts are
recorded as *held*, and held ones are never sent later. Only the control plane
sends.

Administrators add channels on the same page. Their secrets are encrypted with
`ARTEMIS_ENCRYPTION_KEY` and never shown again.

| Channel | Needs |
| --- | --- |
| Slack | An [incoming webhook](https://docs.slack.dev/messaging/sending-messages-using-incoming-webhooks) address |
| Email | `ARTEMIS_SMTP_*` on the server, and up to 20 recipients |
| Telegram | A bot token from @BotFather and the chat's id; add the bot to the group first |
| PagerDuty | The routing key of an Events API v2 integration, and the region. The alert is resolved in PagerDuty when the monitor recovers; deleting or turning off a monitor while it fires leaves it open there |
| Webhook | An `http(s)` address that takes a JSON `POST`. Addresses of the server itself and link-local ones are refused |
| Microsoft Teams | A group chat id per team, and `OBSERVABILITY_NOTIFY_WEBHOOK_URL` |

A channel names the teams that use it. It gets every alert of the workspaces
shared with those teams, or, with that turned off, only alerts of monitors that
choose it. A monitor that chooses channels sends to those alone. *Send test*
tries a channel at once; it needs the server lock open but not the switch.

**Silences** (on the Monitors page, for whoever may edit monitors) hold alerts
back for a maintenance window or for quiet hours that repeat every week, for one
monitor, service, host or label (`*` stands for any text), or for the whole
workspace. Hours follow the silence's time zone, through daylight saving too.

- Monitors keep checking and their history stays. The messages are listed as
  *Silenced*.
- What is still wrong when a silence ends, or is ended early, is announced then.
- A recovery is told only to channels that heard of the alert, also during a
  silence, so an open PagerDuty incident is still resolved.
- An alert that does not say what the silence asks for (a host, for a service's
  error rate) is not silenced.

A webhook with a signing secret gets `X-Artemis-Timestamp` and
`X-Artemis-Signature: sha256=<hex>`, the HMAC-SHA256 of
`<timestamp>.<raw body>`. Check it, and refuse old timestamps.

## AI assistants (MCP)

`<ARTEMIS_PUBLIC_URL>/api/mcp` speaks the
[Model Context Protocol](https://modelcontextprotocol.io) over streamable HTTP.
Each person makes an access token under *Account* and gives it to their
assistant; that page has the setup for each client. For Claude Code:

```bash
claude mcp add --transport http artemis https://insight.example.com/api/mcp \
  --header "Authorization: Bearer artemis_mcp_…"
```

An assistant starts from `list_workspaces` and `get_health`, then follows a
problem through services, errors, logs, traces, metrics, deployments,
Kubernetes, hosts, databases, SLOs, monitors and incidents. The
`find_root_cause` prompt does that as one investigation.

What protects the data:

- A token acts as its owner: same role, same workspaces, checked on every
  call. It opens `/api/mcp` only, never the web app's API or user management.
- Tokens are read-only unless made with *Read and triage*, which adds opening
  and updating incidents and marking errors. Viewers cannot make those.
- They last at most 90 days, are stored as a SHA-256 hash, and stop at once when
  revoked, when the owner is disabled, or when their password changes. Tokens of
  people who only use single sign-on pause 7 days after their last sign-in, since
  Artemis is not told when the identity provider removes someone. Disable the
  account in *Users & Teams* to stop them at once.
- Passwords, keys and tokens that applications logged are replaced with
  `[redacted]`, and invisible characters are removed. This works by pattern, so
  it cannot catch every secret: keep secrets out of logs.
- Log lines and error messages can be written by attackers to mislead an
  assistant. Artemis tells it to treat them as data, but no server can guarantee
  a model obeys. Prefer read-only tokens, and keep the assistant's own
  confirmation on for the tools that change something.
- Each token may make 120 calls a minute, 6 at once, counted per server. Every
  call is logged with the user, the token's id, the tool and the workspace.

What an assistant reads goes to its AI provider. Serve Insight over https, so
tokens are not readable on the way. Assistants that only sign in with OAuth,
such as connectors added on claude.ai, cannot connect yet.

## Tests

```bash
cd api && go test ./...      # database tests need ARTEMIS_TEST_DATABASE_URL and ARTEMIS_TEST_PG_*
cd web && npm run typecheck && npm test
```

## License

See [LICENSE](LICENSE).
