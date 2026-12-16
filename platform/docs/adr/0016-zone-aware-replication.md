# ADR 0016: Zone-aware replication across PDC and DRC

Status: proposed, 2026-12-06. Waiting for approval; nothing is built.

## Context

At 16:12–16:19 UTC on 2026-12-06 the DRC subnet (dr-storage1/2/3) became unreachable. Its containers then restarted. The impact:

- Metrics queriers refused about 857 queries with "too many ingesters unavailable".
- Agent `up` samples per minute dropped from about 1490 to 350–520.

The cause is the ring's placement. `Ring::owners` takes the first `replication` distinct members after a key's hash and knows nothing about sites. With RF=2 it behaves like this:

- **Metrics:** 6 ingesters, 3 per site. About 2/5 of keys have both replicas in one site, and about 1/5 have both in DRC.
- **Traces, logs, profiles:** 3 ingesters each, 2 of them in DRC. One key in three is DRC-only.
- **Queriers:** they tolerate `replication - 1 = 1` failed ingester. Losing a site fails every read.
- **Placement is not pinned:** pods can move to any node. The storage class `longhorn-single` keeps one replica on one node, and Longhorn attaches it over the network.

Nodes already carry `topology.kubernetes.io/zone` set to `pdc` or `drc`.

## Decision (proposed)

1. **Each member has a zone.** The cluster config gains `zones = { "<member url>" = "pdc", ... }`. Without it, rings behave exactly as today.
2. **Owners spread over zones.** `owners()` walks the tokens as now, but it skips a member whose zone already holds a replica until every zone holds one. With RF=2 and 2 zones, every key gets one PDC copy and one DRC copy. Writes stay deterministic and identical on every distributor, because the ring is static config.
3. **Zone reads.** A query succeeds when every failed ingester is in one zone, even if more than `replication - 1` failed. This holds only if every key has a replica outside that zone, which item 2 guarantees. Answers are deduplicated as today.
4. **Pinned placement.** Each store's ingester StatefulSet splits into `-pdc` and `-drc` StatefulSets with required node affinity on the zone label. That way a member's zone in config cannot drift from where its pod runs.
5. **Even zones.**
   - **Metrics:** 3 + 3, as today.
   - **Traces, logs, profiles:** go to 2 + 2. With 3 ingesters, the only PDC member would hold a copy of every key.

## Migration

Renaming members moves every key to new owners. Queriers already ask every ingester, so old data stays readable when the old StatefulSets stay running as read-only members. They are not in the write ring, but they stay in the query list until their data ages out. For metrics that is `retention_secs` = 30 days. After that, their PVCs can be deleted, with approval.

New writes are zone-safe from the cutover onward. History written before the cutover keeps today's single-site exposure until it expires.

Rollout order, one store at a time:

1. Ring and query code, with tests. Existing configs keep identical owners.
2. Profiles.
3. Logs.
4. Traces. The rollup ring in `rollup.rs` uses the same `Ring`.
5. Metrics.

## Costs and risks

- **Resources:** traces, logs and profiles each gain one ingester and one PVC. Metrics needs no extra pods.
- **Cross-site traffic:** every write crosses the site link once per key, which is true today for about 3/5 of keys anyway.
- **Rolling restarts** must restart one zone at a time. Otherwise a key can lose both replicas during the roll, as can happen today.
- **Old StatefulSets** stay running for up to 30 days, at their current memory.

## Alternatives

- **RF=3 without zones:** this still leaves some keys in one site, and it costs 50% more storage.
- **Pinning by ordinal:** a StatefulSet cannot set node affinity per pod.
- **Learning zones at runtime:** distributors could disagree about owners while pods move.
