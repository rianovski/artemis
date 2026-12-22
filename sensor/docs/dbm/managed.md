# Databases added in Artemis Insight (phase 17.3d)

An administrator enters a database in Artemis Insight (Databases › Add
database): engine, host, port, database, TLS, the cluster whose agent can
reach it, and a user. Nothing changes in a Secret or in chart values.

Two kinds of user:

- **Monitoring user** — the DBA already ran `*-setup.sql`. The agent connects
  with it; the setup check lists what is missing.
- **Administrator** — Artemis Insight makes a random password for
  `artemis_monitor`; the agent connects once as the administrator and runs the
  same `*-setup.sql` (made idempotent: the user is created or given the new
  password). When it reports the setup done, Artemis Insight deletes the
  administrator's password. It is never used again.

## Where the passwords are

1. core-api seals each password to the public key of the cluster's agent
   certificate (ECIES: P-256 ECDH, HKDF-SHA256, AES-256-GCM; the associated
   data is `<cluster>/<id>/<field>`). It stores only the sealed box and cannot
   open it again.
2. The cluster component (artemis-sensor-cluster) asks for the list every
   minute on the control endpoint, signed with the agent certificate
   (component `databases`), opens the boxes with `collector.key` and keeps the
   DSNs in memory only. Its next request carries `ok` / `error` and a message
   per database.
3. Nothing in Kubernetes is involved, so an agent that updates itself to
   0.18.1 or newer gets this with no `helm upgrade`. (0.18.0 used a
   ConfigMap and needed one; 0.18.1 replaces it.)

Artemis Insight must run phase 17.3d's control endpoint before agents 0.18.1
are published: an older one would read the component's request as the
controller's check-in.

SQL Server always encrypts the connection; the server's certificate is
verified only with TLS on and verified (most internal servers have a
self-signed one).

A new install has a new key: the boxes no longer open, the database shows
"re-enter the password", and it is added again.

PostgreSQL follows libpq's `sslmode`. Artemis Insight sends two switches, `tls` and
`tls_verify`: TLS off gives `disable`; TLS on without verifying gives
`require`, which encrypts without verifying the server's certificate (Google
AlloyDB and Cloud SQL serve a self-signed one that is itself a CA, refused as a
server's certificate with `CaUsedAsEndEntity`); TLS on and verified gives
`verify-full`, the certificate and host name verified against the public roots, or against the CA certificate pasted in
the form (`tls_ca`: Amazon RDS, a company CA). PostgreSQL then trusts only that
CA; SQL Server trusts it besides the system's. An agent older than the field
keeps using the public roots, so it refuses such a server until it is updated.
An older Artemis Insight that sends no `tls_verify` gets TLS verified, as before. SQL Server
trusts the server's certificate unless TLS is on and verified. A DSN in an
environment variable can ask for `verify-full` (or `verify-ca`, read the same)
with the instance's `ca_env`.

MySQL over TLS is not supported yet (the agent's MySQL client has no TLS
option); PostgreSQL and SQL Server honour the TLS switch.
