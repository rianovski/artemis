# Rencana sharding Artemis (gaya Mimir/Loki/Tempo)

Status: **disetujui 2026-12-01**: RF=2, 3 ingester metrics + 2 untuk traces/profiles/logs, PVC ingester Longhorn replika 1, metrics dulu. Mengganti asumsi
single-node di ADR-0006 untuk hub Artemis.

## Kenapa

Sejak M5 (2026-11-30) Artemis jadi satu-satunya store hub. Tiap sinyal jalan
sebagai **satu pod** (StatefulSet replicas 1):

| Store | CPU | Memori | Node |
|---|---|---|---|
| metrics | ~1,4 core | 2,4–3 Gi (OOM di 8 Gi saat query berat, 2026-12-01) | storage3 |
| traces | <0,1 | ~0,6 Gi | dr-storage3 |
| profiles | <0,1 | ~0,7 Gi | dr-storage3 |
| logs | <0,1 | ~0,4 Gi | storage2 |

Masalahnya bukan rata-rata beban, tapi: (1) satu node mati = satu sinyal mati,
(2) query berat dan write menumpuk di satu proses (OOM 2026-12-01 bikin backlog
buffer 7,7 GB), (3) kapasitas dibatasi satu node.

## Bentuk

Per sinyal, tiga peran, satu binary dengan `role` di config (seperti
`-target` di Mimir):

```
        writes                                   reads
 gateway/tee/alloy ──► distributor (N, stateless) ◄── query-proxy ──► querier (N, stateless)
                            │ hash ring, RF=2                              │ fan-out ke semua ingester
                            ▼                                              ▼
              ingester-0   ingester-1   ingester-2  …  (StatefulSet, PVC sendiri, anti-affinity per node)
```

- **ingester** = store yang sekarang, apa adanya (TSDB/journal, WAL,
  retention, disk guard, `/settings`). Tidak tahu soal ring.
- **distributor**: auth, validasi, pecah batch per shard key, kirim ke
  `RF` ingester pemilik. Punya **spool di disk per ingester** (pengganti
  vmagent buffer / artemis-buffer), jadi ingester restart = antre, bukan hilang.
  Write di-ack setelah masuk spool lokal minimal 1 replika sukses.
- **querier**: fan-out ke semua ingester, gabungkan, buang duplikat replika,
  lalu evaluasi. Stateless, bisa ditambah untuk beban query.

### Shard key

| Sinyal | Key | Alasan |
|---|---|---|
| metrics | hash(tenant, label set series) | sebaran rata, satu series satu tempat |
| logs | hash(tenant, label stream) | sama dengan Loki |
| traces | hash(traceID) | semua span satu trace di satu ingester: trace-by-ID cuma tanya pemiliknya; span metrics/service graph tetap lengkap (readiness T6) |
| profiles | hash(tenant, label series) | sama dengan Pyroscope v2 |

### Ring

Mulai **statis**: daftar ingester dari ordinal StatefulSet (`ingester-0..N-1`,
DNS headless), token virtual per ingester (consistent hashing). Tanpa
memberlist/etcd.

Menambah ingester **tidak perlu memindahkan data**: ring hanya menentukan
tujuan *write*; querier selalu bertanya ke *semua* ingester lalu menggabungkan.
Series yang pindah pemilik sementara ada di dua tempat dan digabung saat
query. Data lama habis sendiri oleh retention.

### Query

- **metrics**: querier mengambil sampel mentah (select per matcher + rentang)
  dari semua ingester lewat API internal, dedupe replika (sampel sama di
  timestamp sama), lalu menjalankan engine PromQL yang sudah ada sebagai
  library. Tahap lanjut: push-down agregasi yang aman (`sum`, `count`, `rate`
  per shard) supaya data yang lewat jaringan kecil.
- **logs**: fan-out LogQL per ingester untuk filter/stream, gabung + urutkan;
  agregasi metrik LogQL di-push-down per shard lalu dijumlah.
- **traces**: search → fan-out + gabung + limit; trace-by-ID → hanya ke RF
  pemilik traceID; TraceQL metrics di-push-down dan dijumlah.
- **profiles**: flame graph dan SelectSeries bisa dijumlah per shard (pohon
  stack dijumlahkan), jadi push-down penuh.

### Replikasi dan disk

RF=2 di aplikasi. Longhorn saat ini juga mereplikasi volume, jadi untuk PVC
ingester **replika Longhorn diturunkan ke 1** (StorageClass baru
`longhorn-single`), kalau tidak disk jadi ×4. Total disk ≈ 2× data
(sekarang ~290 Gi terpakai di 4 PVC → ~580 Gi).

## Progres

- **2026-12-01 P1 metrics jalan shadow** (artemis-metrics 0.2.37,
  `deploy/artemis-hub/metrics-cluster.yaml`): crate `artemis-cluster` (ring
  256 token/ingester, spool FIFO segmen + CRC + cursor), role
  `[cluster] role = ingester|distributor|querier`. Distributor: 8 antrean
  berurutan per ingester (series → antrean tetap, jadi urutan per series
  terjaga), record snappy apa adanya. Querier: `query::Source` di atas
  `/internal/v1/select` + `/internal/v1/metadata` semua ingester, gabung +
  dedupe replika, tahan `replication-1` ingester mati. Buffer vmagent kirim
  ke store lama **dan** distributor (antrean sendiri, di PVC).
  Beban awal: tiap ingester ~0,3 core / ~0,4 Gi.
- **2026-12-01 cut-over darurat metrics** (0.2.38–0.2.46): store single-pod
  tertinggal ~13 GB tulisan dan balas 429, UI Artemis Insight mati. Baca
  (query-proxy) dan vmalert dipindah ke querier; ingester 3 → 6,
  distributor 1 → 2. Yang ketemu dan dibetulkan:
  - fsync spool paralel + batching kiriman (0.2.38/0.2.39), maks 2 kiriman
    bersamaan per ingester per distributor (`sends_per_ingester`).
  - Querier tidak memegang lock engine-nya yang kosong (0.2.40).
  - Engine: `Mutex` → RwLock; writer antre satu-satu lewat gerbang dan
    mengalah ≤50 ms ke query yang menunggu (0.2.42/0.2.44/0.2.45) — RwLock
    std mendahulukan writer, query kelaparan saat distributor mengejar.
  - Querier menjawab begitu `N - (RF-1)` ingester menjawab, sisanya diberi
    300 ms (0.2.43).
  - **Penyebab utama 429**: runtime `max_blocking_threads(8)` — querier
    cuma jalan 8 query sekaligus (menunggu jaringan, CPU nganggur), 248
    slot lain antre. Sekarang querier = `max_inflight_requests + 8`,
    ingester 16 (0.2.46). Setelah itu baca ~99 % OK dengan 2 distributor
    menulis.
  - Ingester: `startupProbe` (replay WAL >60 s setelah backlog).
  - Roll ingester satu per satu (partition), jangan `apply` saja: policy
    `Parallel` menjatuhkan >1 ingester sekaligus (RF=2 → data bolong).
- **2026-12-01 siang: artemis-hub store dipensiunkan** (0.2.47–0.2.51):
  - Store single-pod **dibekukan** 06:18 UTC: buffer vmagent cuma kirim ke
    distributor. Antrean lama dipindah ke `/data/retired` (14 GB, tidak
    dihapus); folder antrean distributor di-rename `2_…` → `1_…` (nama =
    `<index>_<xxh64(url)>`) supaya backlog 7 GB tidak hilang.
  - Ring utuh sejak 03:00 UTC (jumlah series sama dengan store lama).
    Querier memecah `query_range`: langkah sebelum `history_until_ms`
    dievaluasi utuh oleh store lama (hasil saja, bukan sampel mentah),
    sisanya oleh ring, digabung per series. Gagal history → ring saja.
    Store lama 0.2.50 (32 blocking thread). Versi awal (0.2.47–0.2.48)
    menarik sampel mentah dari store lama dan membuatnya 429 → diganti
    pemecahan range ini (0.2.51), store lama idle (~1m CPU) dengan UI 200.
    Matikan: komentari `history*` di querier.toml lalu restart querier.
  - Loki dimatikan (replika awal di
    `~/.config/artemis-hub/logs-cutover/loki-replicas-before.txt`, PVC
    disimpan): hub-gateway `/agent/logs/otlp/v1/logs` dan rum-tee
    `/otlp/v1/logs` langsung ke artemis-buffer; Service `artemis-loki`
    memilih legacy-shim (port 13100 → API Loki artemis-logs) untuk
    artemis-vulns. Legacy-shim `artemis-vmselect` → querier.
  - Rule vmalert store (Tempo/Loki/VM) diganti metrik Artemis
    (`component="artemis"`, scrape alloy.apm `telemetry_backends`);
    nama alert tetap (teks UI di console `hub.go`).
- Belum: antrean vmagent → distributor dikejar (~12 GB, turun ~190 MB/min),
  compare querier vs single-pod ≥95 % (izin dulu, beban baca berat), uji
  matikan satu node, store single-pod di-scale 0, lalu
  traces/profiles/logs (P2).

- 2026-12-01 siang (0.2.52–0.2.56):
  - Querier OOM dua kali (replay vmalert, lalu `last_over_time(span_calls[24h])`
    dari hub). Sekarang: batas memori bersama `cluster.memory_bytes` (3 GiB,
    estimasi planner), `max_input_points` per jawaban ingester 20M (dulu
    200M), dan `cluster.latest_pushdown` (ingester ≥0.2.55 hanya mengirim
    titik terakhir untuk `last_over_time`; trimming menyimpan titik nyata
    terakhir melewati staleness marker).
  - 422 di UI dicatat per query (`query refused`). Ketemu `increase((x)[1h:1m])`
    (panel deadlock DBM): counter function di atas subquery kini didukung.
  - ingester-0 (node dr-storage2, satu node dengan metrics-buffer) tertinggal:
    distributor dan querier dijauhkan (anti-affinity; querier *required*),
    `cluster.send_bytes` 8 MiB (dulu 4 MiB tetap). Backlog d1→ingester-0
    sebagian besar sampel basi (di-drop sebagai out-of-order).
  - vmalert: `concurrency` per grup (unified-slo 4, health/apm/backends 3,
    tags 2) — patch live CM `artemis-vmalert-rules` (drift Helm; backup di
    `~/.config/artemis-hub/vmalert/`). unified-slo 64 s → 17 s per putaran.
  - Recording rule 03:00–06:40 UTC hanya sebagian (vmalert menilai data yang
    masih tertahan di spool). Replay vmalert tidak bisa mengisinya: ring dan
    store lama sama-sama `skip_out_of_order`, seri yang sudah punya sampel
    lebih baru membuang sampel lama. Perlu ingest out-of-order ke blok lama
    (belum ada). Data mentah lengkap; dip nyata 06:20–07:10 dari insiden.
- 2026-12-01 sore (0.2.57–0.2.60):
  - **Ingest out-of-order** (`limits.out_of_order_window_secs`, ingester 86400):
    sampel yang lebih tua dari lag head masuk ke head OOO per tenant (WAL
    tenant|0x80, ikut checkpoint), di-flush jadi blok level-0
    `out_of_order` setelah idle 2 menit / 1 juta sampel. Reorder dalam lag
    tetap `skip_out_of_order`. Replay vmalert mengisi recording rule
    03:00–06:40 (SLO 124 → ~1.900 seri di 03:00) dan rate5m 10:00–10:50.
  - Rate5m kosong mulai 09:58: semua 16 koneksi vmagent nempel di
    distributor-1 sejak restart 07:57, antrean vmagent 3,8 GB. `close_every`
    (0.2.58) menyebar koneksi, tapi seri jadi lewat dua distributor dan
    saling selip (setengah backlog ingester-0..2 di-drop OOO). Final:
    vmagent `-remoteWrite.shardByURL` ke Service per-pod
    `artemis-metrics-distributor-{0,1}`. Spool 5 GiB per ingester (2 GiB
    penuh dan men-drop bagian ingester-2).
  - Ingester mengejar backlog lambat karena semua kerja write di bawah lock
    engine: 0.2.59 menyiapkan write (konversi, label kanonik, sort) di luar
    lock; ingester-0 49k → 93k sampel/s saat mengejar.
  - Querier OOM 8 GiB (12:35, 12:53): gate memori dicek setelah decode
    semua jawaban. 0.2.60 mereservasi 4× byte jawaban sebelum decode.

## Tahap

| Tahap | Isi | Perkiraan |
|---|---|---|
| P1 | Ring + distributor (dengan spool) + querier untuk **metrics**; 3 ingester. Jalan **shadow**: tee mengirim ke distributor di samping store sekarang, querier dibandingkan dengan store sekarang (live compare ≥95 % seperti sebelumnya). | ~1 minggu |
| P2 | Traces (traceID), profiles, logs: distributor + querier, shadow + compare. | ~1 minggu |
| P3 | Cut-over per sinyal (query-proxy + gateway/tee), uji gagal: matikan satu node saat beban, restart ingester, tambah ingester ke-4. Push-down agregasi metrics. Store lama single-pod di-scale 0, PVC disimpan. | ~1 minggu |

Tiap tahap: tidak ada downtime write, rollback = arahkan balik ke store
single-pod yang tetap jalan sampai cut-over.

## Yang perlu diputuskan

1. **RF**: 2 (disk ×2, tahan 1 node mati) atau 3 (disk ×3, tahan 1 node mati
   dengan quorum seperti Mimir). Usulan: **2**.
2. **Jumlah ingester awal**: 3 per sinyal (metrics), 2 untuk traces/profiles/logs
   yang ringan. Usulan: **3 metrics, 2 lainnya**.
3. **Longhorn replika 1** untuk PVC ingester (replikasi dari RF aplikasi).
   Usulan: **ya**.
4. Urutan: **metrics dulu** (paling berat, paling sering dibaca).
