# Agent metrics spool validation

`make agent-metrics-spool-test` exercised the release agent in Colima with
an isolated HTTP responder. Two acknowledged requests survived SIGKILL and
a torn WAL tail. The next request received HTTP 503 with the in-flight batch
counted against the queue. Recovery preserved request order and sent identical
bytes for the first retried batch. The test also covered a second writer, an
export URL change, graceful stop, partial success, terminal rejection, and
`Retry-After`. A separate 4 MiB tmpfs filled to ENOSPC caused HTTP 503 with zero
accepted points. The checkpoint test forced WAL rotation with a pending batch
and verified acknowledgement order across reopen.

The scrape fixture replayed a byte-identical Snappy remote-write batch after
SIGKILL, with new scrapes disabled after restart. Prometheus 3.15.1 returned
the original sample and its relabeled series.

The release bundle ran under the native systemd unit on Flatcar 4757.2.3
ARM64 in QEMU. With the TLS gateway stopped, the agent acknowledged one
point and reported one buffered point and zero exports. After guest reboot,
the agent recovered that point from its systemd state directory. Starting
the gateway and metrics backend exported the point through TLS and made it
queryable. A subsequent agent restart recovered zero pending points. The
guest was powered off after validation.

Both Linux bundles passed checksum and version checks. The measured
admission overhead and raw compatibility results are in the
[paired spool run](../../benchmarks/results/phase1-metrics-spool-linux-arm64-20261110/README.md).
