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

SQL Server without the TLS switch still encrypts the connection but does not
verify the server's certificate (most internal servers have a self-signed
one); with it, the certificate is verified.

A new install has a new key: the boxes no longer open, the database shows
"re-enter the password", and it is added again.

MySQL over TLS is not supported yet (the agent's MySQL client has no TLS
option); PostgreSQL and SQL Server honour the TLS switch.
