# Artemis Insight

The web app for the Artemis/Artemis observability stack: one place to see
metrics, logs, traces, profiles, mobile and browser RUM, security signals and
databases, and to manage the Artemis Sensors, hub, workspaces and who can see
what.

- **Monitoring**: the observability views (services, APM, logs, traces,
  infrastructure, mobile, RUM, session replay, SLOs, monitors, security, …).
- **Manage** (administrators): setup guides, workspaces and their
  applications, team access, agents, hosts and the hub.
- **Users & Teams** (administrators): who can sign in, their role, and the
  teams workspaces are shared with.
- **Sign-in**: username and password, single sign-on over OIDC, or both.

## Layout

| Folder | What it is |
| --- | --- |
| `api/` | Go server (`cmd/artemis-insight`): sign-in, users and teams (`internal/auth`), the observability API (`internal/observability`), and it serves the built web |
| `web/` | React + Vite app: the shell, sign-in and admin pages (`src/app`) and the observability views (`src/observability`) |
| `docs/history/` | Design and validation notes from the module's earlier phases |

## Run it

With Docker:

```bash
cp .env.example .env    # fill in POSTGRES_PASSWORD, ARTEMIS_ADMIN_PASSWORD, ARTEMIS_ENCRYPTION_KEY
docker compose up --build
```

Then open http://localhost:8080 and sign in as the administrator from `.env`.

Without Docker (Go 1.26, Node 22, a Postgres you can reach):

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
| `ARTEMIS_OIDC_ISSUER`, `_CLIENT_ID`, `_CLIENT_SECRET` | Single sign-on; the redirect URI is `<ARTEMIS_PUBLIC_URL>/api/auth/oidc/callback` |
| `ARTEMIS_OIDC_NAME`, `_SCOPES`, `_ADMIN_EMAILS`, `_DEFAULT_ROLE`, `_AUTO_CREATE` | Button label, scopes, who becomes administrator, the role of new users, and whether unknown people get an account (`false`: only users made here, linked by email) |
| `ARTEMIS_QUERY_URL`, `ARTEMIS_QUERY_CLIENT_CERT`, `ARTEMIS_QUERY_CLIENT_KEY` | The hub's PromQL route and its mTLS client pair |
| `ARTEMIS_OBSERVABILITY_CONTROL_PLANE` | On by default: agents enroll here and the hub reads its settings here. `false` on a second, read-only instance |
| `ARTEMIS_ENROLL_CA_CERT`, `ARTEMIS_ENROLL_CA_KEY`, `ARTEMIS_ENROLL_ROOT_CA`, `ARTEMIS_ENROLL_TRUST_BUNDLE` | The CA agents enroll against (each may be `<NAME>_FILE`); without them enrollment answers 503 |
| `ARTEMIS_HUB_CONTROL_KEY` | Key the hub's controller uses |
| `ARTEMIS_SOURCE_HOSTS`, `ARTEMIS_SOURCE_TOKEN` | Git hosts stack frames may link to, and a read-only token to show the code |
| `ARTEMIS_GATUS_URLS`, `ARTEMIS_SYNTHETICS_ALLOWED_HOSTS` | Uptime checks |
| `OBSERVABILITY_AZURE_*` | Azure Monitor reader (optional) |
| `OBSERVABILITY_NOTIFY_ENABLED`, `OBSERVABILITY_NOTIFY_WEBHOOK_URL` | Monitor notifications (off unless set) |

## Roles

| Role | Sees | Can change |
| --- | --- | --- |
| Administrator | Every workspace | Everything: Manage, Users & Teams |
| Operator | Workspaces shared with their teams, or with them | Dashboards, monitors, saved views, notebooks and issue triage there |
| Viewer | Workspaces shared with their teams, or with them | Nothing |

A workspace is shared with a team under Manage › Workspaces › Team access; a
single application can also be opened to more people with its *Manage
permissions* button.

## Tests

```bash
cd api && go test ./...      # database tests need ARTEMIS_TEST_DATABASE_URL and ARTEMIS_TEST_PG_*
cd web && npm run typecheck && npm test
```

## License

See [LICENSE](LICENSE).
