# Profiles on disk, and Pyroscope's ingest rules (M2 profiles)

Status: implemented and measured, 2026-11-26; symbol tables per frame (format 2) 2026-11-27 (results below). Branch `profiles-on-disk`. Follows the M2
profiles stage in [artemis-hub-migration-plan.md](artemis-hub-migration-plan.md)
(§3, M2): every Alloy push got 400 `label shape or duplicate names`, and the
agent's pushes got 429 `retained profiles or bytes` within minutes.

## Why

| | Artemis profiles v0.2.x | Hub |
|---|---|---|
| Storage | every retained profile in memory (`by_time`, `by_id`) | ~43 profiles/s, 15 days: ~56 M profiles |
| Limit | 4096 profiles / 32 MiB a tenant, 8192 / 96 MiB in all, for the **whole** retention | Pyroscope ~0.6 GiB RAM, 50 Gi PVC |
| Labels | names `[A-Za-z_][A-Za-z0-9_]*` ≤ 64, values ≤ 256, no control characters, ≤ 32 | Alloy sends dotted names; Pyroscope accepts them |
| Stacks | a sample deeper than 128 frames (inline frames counted) refuses the push | stacks up to ~290 frames |

The limit is the design, not a setting: the store has to keep sealed data on
disk and only a bounded head in memory, as logs and traces already do
([r4-logs-traces-storage.md](r4-logs-traces-storage.md)).

## Pyroscope's rules (verified in v1.18.1, `dd2622d`)

Read from the source of the tag, not from memory:

- `pkg/validation/validate.go` `ValidateLabels`, `SanitizeLegacyLabelName`,
  `handleSanitizedLabel`, `ValidateProfile`;
- `pkg/validation/limits.go` defaults;
- `pkg/model/labels.go` `LabelsBuilder` (`pprofsplit.VisitSampleSeries` runs
  every series through it before validating);
- `prometheus/common` v0.66.1 `UTF8Validation.IsValidMetricName`.

Labels, in this order:

1. A label with an empty value is removed. `LabelsBuilder.Reset` marks its
   name deleted, so **every** label of that name goes.
2. None left: refused. Sorted by name.
3. More than **30** labels (`max_label_names_per_series`): refused. This
   counts `__delta__`, which the head drops only later.
4. `__name__` must be non-empty valid UTF-8 (UTF-8 mode, not the legacy
   name rule). `service_name` must be non-empty.
5. Per label, in sorted order:
   - name over **1024** bytes or value over **2048** bytes: refused (checked
     on the name before sanitizing);
   - the name must be `[A-Za-z_.][A-Za-z0-9_.]*` (a digit is fine except
     first). Each `.` becomes `_`;
   - a sanitized name that now equals another label's name: same value,
     the sanitized copy is dropped; different value, refused
     ("duplicate after sanitization");
   - two labels with the same name as sent: refused, even with equal values;
   - values may hold any UTF-8, control characters included.

Profiles:

- `max_profile_stacktrace_depth` **1000**, and a deeper sample is **cut, not
  refused**: `s.LocationId = s.LocationId[len-1000:]`. `LocationId[0]` is
  the leaf, so the frames dropped are the leaf-most ones and the root side
  is kept. The limit counts location IDs; inline frames do not count. The
  hub's ~290 frames are never cut.
- `max_profile_size_bytes` 4 MiB decoded; `max_profile_stacktrace_samples`
  16000; `max_profile_stacktrace_sample_labels` 100.
- `max_profile_symbol_value_length` 65535: a longer string keeps its last
  65535 bytes. Go then rejects the profile if the cut split a character
  (`invalid utf8 string`); Artemis does the same.
- No limit on locations, functions, mappings, strings, inline lines or
  comments other than the 4 MiB size; negative sample values are accepted.

Artemis takes all of the above. When a sample or string is cut, the stored
pprof is the re-encoded, cut profile, so replay and reads see what queries
used. The producer limits in `artemis_protocol::pprof` (`MAX_STACK_DEPTH`
128, `MAX_PROFILE_BYTES` 1 MiB, `MAX_LOCATIONS`) stay as they are: they are
what Artemis' own profiler and agent emit, not what the store accepts.

Kept different from Pyroscope, and why:

- A profile is not split into series by its pprof sample labels, and
  Pyroscope's default relabel rules (`godeltaprof_*`, `wall`→`process_cpu`)
  are not applied. The hub's Alloy runs only `pyroscope.ebpf`
  (artemis-sensor chart 0.17.6), which sends neither.
- Sample types stay limited to the known CPU, wall, off-CPU, memory,
  goroutine, block and mutex types; `pyroscope.ebpf` sends `cpu`
  nanoseconds.
- `time_nanos` 0 is refused; Pyroscope uses the receive time.
- Identical pushes are stored once, as before (Pyroscope keeps both).

## Storage design

```
push ─► journal + head (bounded, newest minutes) ─► queries
             │ head full (bytes, count) or older than seal_age
             ▼
         level-0 block per tenant: blocks/<tenant>/<through>.blk
             │ maintenance: all blocks of a settled hour
             ▼
         merged block per tenant-hour ─► queries
             │ retention / disk guard: delete whole files below the floor
```

- **Unit.** A *series* is a label set plus its profile types (the
  `SeriesKey`). A block frame holds one series' profiles in time order.
  The frame key is the series; postings map `name\0value` to frames.
  Frames stop at 4096 profiles or ~4 MiB encoded, so a decode stays small.
- **Symbols once a frame (format 2).** A frame keeps its symbol tables
  once (`symbols.rs`): strings, resolved frames (a symbol: name, system
  name, file, line, column; or, for a location without symbols, an
  address: module, build ID, offset, relative), and stacks as frame IDs,
  root first. Each profile keeps its ID, times, period, pushed size, the
  total per type, and its samples as stack IDs and one value per series
  type. Stack IDs are sorted and stored as differences (a profile's samples
  are a set). When every value is a multiple of the period (count × period,
  as eBPF CPU profiles are) the counts are stored. Frames are exactly what
  `Stacks` resolves from a pprof, so a merge of tables gives the same flame
  graph as a merge of the pprof. Pyroscope does the same in spirit
  (symbols and stack IDs per block, samples as stack ID and value). Format
  1 (a pprof per profile) never ran outside tests; it is refused on open.
- **Head.** As today (time order, journal, checkpoint by hour, raw pprof),
  but it holds only what is not sealed. A seal parses each head pprof once
  and resolves it into the frame's tables; a merge moves stacks between
  tables without any pprof. It seals when it reaches `seal_bytes` (32 MiB)
  or three quarters of a profile-count limit (whole head), or when it
  spans more than `seal_age_secs` (300 s; everything older than the
  newest minus `seal_grace_secs`, 30 s). The old limits now bound the
  head, so a 429 means sealing cannot keep up, not that retention is full.
- **Crash safety.** As logs: block metadata keeps the journal sequence the
  seal covered and its time boundary. Replayed records at or below that
  sequence and below the boundary are already in a block and are skipped.
  A merged block lists the files it replaces; leftovers are deleted on open.
- **Merging.** Maintenance merges every block of the oldest settled hour
  (ended more than an hour before the newest profile) into one, off the
  engine lock, as logs does. That keeps the 15-day block count at ~360 a
  tenant and puts each series' hour in one or two frames. At the hub's rate
  the head seals every ~20 s (32 MiB of ~35 KiB profiles), ~160 seals an
  hour, and each seal's footer is ~130 KiB; so an hour's seals are also
  merged among themselves once there are 32 of them, before the hour
  settles. A profile is written about three times (seal, early merge, hour
  merge), and an unsettled hour holds a handful of blocks, not 160.
- **Downloads.** A head profile downloads as pushed. A sealed one is a
  pprof rebuilt from the tables: one location per frame, the series' types
  as sample types, the same stacks and values, time, duration and period.
  It is not byte-identical: pprof sample labels, sample types other than
  the known ones, and mapping details beyond module, build ID and the
  relative address are not kept (Pyroscope's download is rebuilt from its
  tables too).
- **IDs.** A profile ID is 32 bytes as before (64 hex): the profile time
  (8 bytes, big-endian) and the first 24 bytes of the SHA-256 of labels and
  pprof. A download by ID reads only the frames covering that time; no ID
  index is kept. Duplicates are dropped by the head on ingest, by merges,
  and by every read (a retry that crossed a seal).
- **Reads.** A read takes, under the lock, the head profiles in range and
  handles to the tenant's blocks, then works without it. Discovery
  (ProfileTypes, LabelNames, LabelValues, Series) reads only the series
  keys of frames that overlap the range, never pprof. SelectSeries uses the
  stored per-type totals and never decodes the symbol tables (they are
  decoded on first use). SelectMergeStacktraces, Diff and the native query
  and compare add sealed profiles' stacks straight from the tables, and
  decode head profiles' pprof one at a time, so memory is the result, not
  the selection. Postings
  of the selector's exact matchers pick the frames.
- **Budgets.** A merge visits at most 100,000 profiles and 50 M frames, and
  its stacks may reach 32 MiB estimated JSON (was 8 MiB: deep stacks of
  long symbols reached that with a few hundred distinct stacks, before
  `maxNodes` cuts the graph); a time series at most 2 M profiles. Over
  that the answer is 429, as before.
- **Retention.** Blocks entirely below the floor are deleted; reads clip to
  the floor, so a block straddling it serves only what is retained. Disk
  guard, snapshots (journal plus linked blocks) and `--compact` work as
  before.
- **Memory.** Head ≤ 32 MiB of profiles plus the interned series; a merge
  holds one series' tables at a time; blocks keep only footers: per frame ~80 bytes and an `Arc` to its series, plus
  postings. Estimate for 15 days at the hub: ~360 merged blocks × ~650
  frames, ~20 MB of frames and ~40 MB of postings.

## Steps and evidence

1. Label and profile rules as above; Alloy-shaped push tests (dotted names,
   2048-byte values, 290 and 1200-frame stacks, sanitized duplicates).
2. Sealing, merging, reads over blocks and head; crash and replay tests;
   the existing tests unchanged in what they check.
3. Hub-scale test (`tests/hub_scale.rs`): 43 profiles/s of agent-shaped
   profiles over a long simulated window, measuring RSS per simulated hour,
   bytes on disk per profile and query latency.
4. `tests/hub-compare/profiles_compare.py`: Alloy-shaped pushes and
   refused pushes compared with Pyroscope 1.18.1, with sealing forced so
   answers come from blocks.

## Results (2026-11-27, format 2)

Hub-scale test, release build, 24 simulated hours
([profiles-hub-scale-24h.log](profiles-hub-scale-24h.log)): 645 series,
43 profiles/s, 3,715,200 profiles, raw pprof 52.9 KiB on average (stacks of
8–60 frames, one in twenty 290; each profile carries only the symbols its
stacks use; 40–120 samples a profile picked uniformly from a pool of 200
stacks per target, values count × period).

| | Format 1 (pprof per profile, 2026-11-26) | Format 2 (tables per frame) |
|---|---|---|
| Accepted | 3,715,200 / 3,715,200 | 3,715,200 / 3,715,200 |
| Ingest | 1,064 profiles/s | 545 profiles/s (13× the hub's rate; a seal parses each pprof) |
| RSS | 232 MiB peak, 220 MiB at hour 24 | 219 MiB peak, 212 MiB at hour 24 (flat) |
| Blocks at hour 24 | 66, 11.7 MiB of footers | 69, 8.7 MiB of footers |
| Disk, all of it at hour 24 | 9,478 B/profile | 400 B/profile (1.38 GiB) |
| Disk growth per hub hour, hours 2–24 | ~1.36 GiB | 41.1 MiB (278 B/profile) |
| 15 days at the hub's rate | ~470 GiB | ~14.5 GiB (+ head, WAL, the unmerged hour) |
| Merge, one service, 1 h (480 profiles) | 207 ms | 32 ms |
| SelectSeries totals, all CPU, 24 h (1.86 M profiles) | 50 s | 2.8 s |
| Discovery, 24 h | 16 ms | 9 ms |

The first 3-hour run of format 2, before sorting stack IDs and storing
counts, grew 428 B/profile an hour (with values that were not multiples of
the period).

`tests/hub-compare/profiles_compare.py` against Pyroscope 1.18.1: 60 / 60
match (Alloy-shaped pushes with 290 and 1200-frame stacks, sanitized names,
1500-byte values, five pushes both refuse), with Artemis answering from 9
sealed blocks.

## Open

- **Real profiles.** The synthetic samples are close to the worst case for
  compression (uniform stack choice, uniform counts). The hub's eBPF
  profiles should compress better, but the 20 Gi fit is an estimate until
  measured on them (M2 replay of a captured hour). The disk guard still
  drops the oldest blocks first if the volume fills.
- **Seal cost.** A seal parses every head pprof once under the engine lock
  (a 32 MiB head is ~600 profiles); ingest is 13× the hub's rate, half of
  format 1. Resolving at ingest (off the lock) is the change if the hub's
  push latency shows it.
- **Downloads of sealed profiles are rebuilt**, not the pushed bytes (see
  Downloads above). Nothing in Grafana or the Artemis UI reads sample labels
  today.
