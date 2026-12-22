# Changelog

Releases before 0.21.0 are described in the commit history.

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
