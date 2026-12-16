# Plan: Artemis siap menggantikan Grafana stack di Artemis hub

Disusun 2026-11-24. Status: **rencana, belum ada implementasi**. Semua angka
"hub" diukur langsung dari cluster hari itu (read-only); semua angka "Artemis"
diambil dari dokumen dan benchmark di repo ini. Estimasi ditandai sebagai
estimasi.

**Lingkup: membuat Artemis siap, bukan migrasi.** Semua pekerjaan dan
pembuktian terjadi di repo dan lab Artemis. Hub tidak disentuh, kecuali dibaca
untuk mengambil angka beban dan contoh query. Migrasi (shadow, dual-write,
cutover) menjadi plan terpisah setelah Artemis dinyatakan siap (§6).

## 1. Tujuan dan batas

Artemis hub (k3s `10.0.1.13`, namespace `artemis-hub`) menerima telemetri
dari agent Artemis di 9 cluster dan menyimpannya di Grafana stack
(VictoriaMetrics, Loki, Tempo, Pyroscope, Alloy). Artemis Insight membaca semuanya
lewat `artemis-query-proxy`. Tujuannya: **Artemis punya semua kemampuan yang
dipakai hub, terbukti di lab dengan beban setara hub, dan lebih ringan dari
komponen yang akan digantikannya.** Jadi saat migrasi nanti dimulai, yang
tersisa hanya pekerjaan deploy, bukan pengembangan fitur.

Yang **tidak** diganti di plan ini (bukan Grafana stack, atau sudah milik
Artemis sendiri):

| Komponen | Alasan tetap |
|---|---|
| Agent Artemis (Rust, di tiap cluster) | Sudah milik sendiri. Artemis cukup menerima protokol yang dikirimnya. |
| `artemis-hub-control`, `artemis-mobile`, `artemis-vulns` | Image Artemis sendiri. |
| `artemis-hub-gateway`, `artemis-query-proxy` (nginx, ±13–50 MiB) | Ringan, dan memegang mTLS (`CN=unified-edge`, `CN=console-query`). Cukup upstream-nya yang diarahkan ke Artemis. |
| `artemis-azure` (Alloy `prometheus.exporter.azure` ×13) | Collector, bukan store. Bisa jadi fase lanjutan (lihat §7). |
| Artemis Insight sebagai UI | Hub tidak memakai Grafana UI, jadi plugin Grafana Artemis tidak relevan di sini. |

## 2. Beban hub hari ini (diukur 2026-11-24)

Total namespace: **±32 GiB RAM, ±4,5 core**.

| Kelompok | Workload | RAM | CPU |
|---|---|---|---|
| Metrics store | vmstorage ×3, vminsert ×4, vmselect ×4, vmalert, vmagent | **±17,1 GiB** | ±2,0 core |
| Remote-write entry | artemis-rw-bridge ×3 (Rust, RW 2.0 → 1.0) | ±3,0 GiB | 0,2 |
| Trace pipeline | alloy-lb ×2, alloy-apm ×2 (spanmetrics, servicegraph, redaksi) | ±4,5 GiB | ±2,0 core |
| Trace store | Tempo distributor/ingester/querier/frontend/compactor/metrics-generator + memcached | ±3,9 GiB | 0,1 |
| Log store | Loki write ×3, read ×2, backend, gateway | ±2,4 GiB | 0,1 |
| Profile store | Pyroscope | 0,6 GiB | 0,06 |
| Lain-lain | hub-control, gateway, query-proxy, mobile, vulns, azure | ±0,6 GiB | — |

**Yang bisa diganti Artemis: ±31 GiB.**

Volume data:

| Sinyal | Angka | Retensi | Penyimpanan |
|---|---|---|---|
| Metrics | **±1,19 juta series aktif**, **±156 rb sample/detik**, churn ±150 rb series baru/jam, ±98 miliar sample | 30 hari | ±77 GB lokal (±0,8 byte/sample termasuk index), RF=1 |
| Logs | 2.518 baris/detik, 1,08 MB/detik, 485 stream aktif | 15 hari (360h) | SeaweedFS S3 |
| Traces | 531 span/detik, 376 KB/detik (±32 GB/hari mentah) | 15 hari (guard 360h, plafon 720h) | SeaweedFS S3 + memcached |
| Profiles | ±43 profil/detik, 84 KB/detik | 15 hari | PVC 50 GiB |

Kesimpulan awal: **logs, traces dan profiles volumenya kecil** dan masuk akal
untuk Artemis. **Metrics adalah kasus berat**: skalanya ±1.000× di atas yang
pernah diukur di Artemis.

## 3. Protokol masuk yang wajib diterima

Ini yang dikirim agent dan komponen lain ke hub. Kalau Artemis tidak menerima
format ini, salah satu sisi harus diubah.

| Jalur | Format | Artemis hari ini |
|---|---|---|
| `/agent/prom/write` → rw-bridge | **Prometheus Remote Write 2.0** | ✅ sejak 2026-11-25 (M2), tanpa histogram native/exemplar (agent tidak mengirimnya) |
| `/agent/otlp/` → alloy-lb | OTLP/HTTP metrics + traces | ✅ |
| `/agent/logs/` → Loki | `loki/api/v1/push` (snappy protobuf) dan `otlp/v1/logs` | ✅ |
| `/agent/profiles/` → Pyroscope | **`push.v1.PusherService/Push`** (Connect) | ✅ (P1, dibandingkan dengan Pyroscope 1.18.1) |
| vmagent, vmalert, Alloy azure | Prometheus Remote Write 1.0 | ✅ |

## 4. Gap per kemampuan

Ukuran: **S** ≈ < 1 minggu, **M** ≈ 1–3 minggu, **L** ≈ 1–2 bulan,
**XL** ≈ > 2 bulan, untuk satu engineer. Semua ini estimasi kasar.

### 4.1 Metrics (pengganti VictoriaMetrics + rw-bridge)

| ID | Gap | Bukti | Ukuran |
|---|---|---|---|
| **M1** | **Skala.** Hub: 1,19 jt series, 156 rb sample/s, churn ±150 rb/jam, 30 hari. Artemis baru diukur di **1.024 series** (±59 KB RSS/series termasuk history; `series-memory-review.json` sendiri bilang itu bukan prediksi kapasitas). Default per-tenant **10.000 series aktif**. Butuh: index series di disk/mmap (bukan semua di heap), postings terkompresi, penanganan churn tanpa index meledak, block storage ±≤1 B/sample, ingest paralel, dan opsi shard. | Diukur | **XL** |
| M2 | **Selesai 2026-11-25.** **Remote Write 2.0 ingest** (symbol table, metadata, created timestamp). Ini sekaligus menghapus rw-bridge (3 GiB). | `metrics-api.md` | M |
| M3 | **Selesai 2026-11-25.** **Fungsi PromQL yang dipakai Artemis Insight tapi belum ada di Artemis:** `label_replace` (21×), `label_join`, `max_over_time` (9×), `min_over_time`, `quantile_over_time` (9×), agregasi `quantile` (5×), `time()` (7×), `timestamp()`, `deriv`, `predict_linear`, `clamp`, `clamp_min`, `changes`, `sort_desc`, `absent`, `absent_over_time`, plus **subquery** (6 query). Yang sudah ada: `rate`, `increase`, `sum/max/min/count/avg/topk`, `histogram_quantile`, `scalar`, `vector`, `on`/`ignoring`/`group_left`, `or`. | Grep 92 file `observability/artemis` + rule vmalert | M |
| M4 | **Performa query di skala hub.** 60 dtk timeout di query-proxy; rule SLO memakai `rate(...[7d])` tiap 30 dtk; halaman Artemis Insight memanggil ulang query yang sama. Butuh: evaluasi paralel per series/step, cache hasil, batas memori per query. Belum ada pengukuran Artemis untuk query di atas 1 jt series. | `artemis-vmalert-rules` | L |
| M5 | **Rules.** 1 rollup, 15 recording SLO, ±40 alert. vmalert jalan dengan `-notifier.blackhole`; Artemis Insight membaca **`ALERTS`** dari store. Pilihan cepat: **vmalert tetap** (329 MiB), cukup diarahkan ke Artemis. Butuh: query API kompatibel untuk vmalert, dan `ALERTS`/`ALERTS_FOR_STATE` tersimpan lewat remote write. Ruler milik Artemis bisa jadi fase lanjutan. | | S (pakai vmalert) / L (ruler sendiri) |
| M6 | **Scrape internal hub** (vmagent: `kubernetes_sd` role pod/node, `dns_sd`, bearer token kubelet, `lowercase`, `labeldrop`). Agent Artemis belum punya target discovery ("Target discovery relabeling … outside" di `COMPATIBILITY.md`). Pilihan cepat: **vmagent tetap** (99 MiB). | | S (tetap) / M (Artemis) |
| M7 | **Retensi yang bisa diubah runtime** dari Manage Observability › Hub (hari ini hub-control menulis retensi vmstorage dan rule disk). Artemis membaca retensi dari config saat start. | `hub-disk-settings` | S |
| M8 | Jalur tenant `0`: `/select/0/prometheus`, `/insert/0/prometheus`. Cukup rewrite di query-proxy dan di config penulis. | | S |
| M9 | **Selesai 2026-11-25** (`[otlp] projection = "alloy"`; 53/53 series sama dengan Alloy 1.20.1). **Kompatibilitas label.** Series dari OTLP harus muncul dengan label yang sama persis seperti sekarang: `exported_job`, `exported_instance`, `job="unified-agent"`, `collector_hub`, `otel_scope_name`, `le="N.0"`, dan `target_info` dibuang. Proyeksi OTLP Artemis punya aturan sendiri (`otel_kind`, dll.). Butuh mode proyeksi "Alloy-compatible". | `unified-hub-config` | M |
| M10 | **Selesai 2026-11-25** (`dialect = "victoriametrics"`). **Semantik MetricsQL, bukan Prometheus.** Hub dibaca lewat VictoriaMetrics, jadi angka Artemis Insight mengikuti VM: `rate`/`increase` tidak mengekstrapolasi dan membagi dengan rentang data yang ada (series yang lebih muda dari window `[24h]` memberi 0,1 di VM vs 0,0084 di Artemis), titik NaN dibuang dari hasil (mengubah `A or B`), plus `tlast_over_time`/`tfirst_over_time`. Dengan churn ±150 rb series/jam, series muda itu umum. Diukur oleh `tests/hub-compare/metrics_compare.py`. | `metrics_compare.py` | M |

### 4.2 Traces (pengganti Tempo + alloy-lb + alloy-apm, ±8,4 GiB)

| ID | Gap | Bukti | Ukuran |
|---|---|---|---|
| **T1** | **Selesai 2026-11-25** (`\|\|`, `=~`/`!~`, `!= nil`, grup bersarang, `\| select(...)`, `statusMessage`, structural `>>`/`>`). TraceQL yang dipakai Artemis Insight tapi belum ada di Artemis: operator **`\|\|`** (OR), **regex `=~`**, grup bersarang `( … )`, **structural `>>` dan `>`** (`endpoint.go`: `{…} >> {kind=client …} > {kind=server}`). `traces-api.md`: "Regex, OR, structural expressions … are outside this subset". Yang sudah ada: `rate()`, `count_over_time()`, `quantile_over_time(duration, …)`, `by (…)`, trace by ID v2, search, tags. | Grep `endpoint.go`, `db_query_services.go`, `trace_flow.go` | L |
| **T2** | **Selesai 2026-11-25** (`[apm]` di artemis-traces; 165/165 series `traces_span_metrics_*` sama dengan Alloy 1.20.1 ber-`alloy.apm` hub; `traces_errors_*` sama setelah T4). **Span metrics generator** setara `otelcol.connector.spanmetrics`: nama `traces_span_metrics_*`, bucket 5ms–10s, dimensi cluster/namespace/project/env/version/status code, batas 10.000 kombinasi, expiry 10 menit. Plus generator **error** (`traces_errors_*` dengan `artemis.error.message` dipotong 200 karakter, batas 3.000). Hasilnya ditulis ke metrics store. | `unified-hub-config` | M |
| **T3** | **Selesai 2026-11-25** (`[apm.service_graph]` di artemis-traces; 314/314 series `traces_service_graph_*` sama dengan connector `servicegraph` Alloy 1.20.1 ber-`alloy.apm` hub, termasuk virtual node `user`/database/peer dan `messaging_system`). **Service graph** dengan **virtual node** (`peer.service`, `db.namespace`, `db.name`, `server.address`, `db.system`, …) dan dimensi cluster/namespace/project/env. Artemis punya service graph client/server, tapi "Virtual and database edges are outside this subset", batas default 256 edge per tenant, dan counter reset saat restart. | `traces-api.md` | M |
| **T4** | **Selesai 2026-11-25** (`[redact]` di artemis-traces, dijalankan sebelum storage dan span metrics; dengan aturan `sanitize` hub, 12/12 trace tersimpan sama dengan Tempo di belakang Alloy dan `traces_errors_*` 5/5 sama). **Redaksi span sebelum disimpan**: hapus atribut yang namanya mengandung authorization/cookie/password/secret/token/api-key, samarkan literal di `db.statement`/`db.query.text`, query string URL, dan pesan status/exception. Artemis punya resource processor (set/hapus key) tapi tidak ada pencocokan regex atau replace pattern. | `unified-hub-config` (transform "sanitize") | M |
| T5 | **Penyimpanan 15–30 hari**: ±32 GB/hari OTLP mentah. Artemis hanya disk lokal ("object-store tiers remain later work"). Butuh salah satu: tier S3 ke SeaweedFS, atau bukti kompresi lokal yang muat di PVC. TraceQL metrics harus menjangkau **168 jam** (`query_frontend.metrics.max_duration`). | `artemis-tempo-config` | L |
| **T6** | **Diputuskan 2026-11-25: satu instance.** Span metrics dan service graph dihitung di proses artemis-traces yang menerima trace, jadi semua span satu trace harus masuk ke instance yang sama; dengan satu instance (rencana R4) tidak perlu alloy-lb. Kalau nanti di-shard, butuh routing per traceID di depan. **Afinitas trace-ID** (alloy-lb melakukan load balancing per traceID supaya spanmetrics/servicegraph lengkap). Tidak perlu kalau trace + generator Artemis jalan satu instance. Perlu kalau di-shard. | | S / M |
| T7 | **Selesai 2026-11-25** (`spss`, `spanSet`/`spanSets`, `serviceStats`). Parameter Tempo yang dikirim Artemis Insight harus diterima, bukan ditolak: `spss` di search (sekarang **semua** search ditolak karena ini), `exemplars` dan `step` dalam detik bulat di metrics. | `logs_traces.go`, `errors.go`, `trace_flow.go` | S |
| T8 | **Selesai 2026-11-25.** **Label waktu bucket TraceQL metrics.** Artemis menaruh setiap bucket satu step lebih lambat dari Tempo 2.8.3. Totalnya sama, tapi grafik Artemis Insight bergeser satu step dan titik terakhir berbeda. | `traces_compare.py` | S |
| T9 | **Selesai 2026-11-25.** **Nama label intrinsik di hasil metrics**: Tempo menulis `name` untuk `by (name)`, Artemis `span:name`. Artemis Insight membaca label per nama, jadi kolomnya kosong. | `traces_compare.py` | S |

### 4.3 Logs (pengganti Loki, ±2,4 GiB)

| ID | Gap | Bukti | Ukuran |
|---|---|---|---|
| **L1** | **Selesai 2026-11-25.** **LogQL metrik yang dipakai Artemis Insight tapi belum ada di Artemis:** **`unwrap`** (11×) dengan `quantile_over_time`, `sum_over_time`, `avg`. Agregasi selain `sum`: **`count`, `count by`, `topk`, `max`**. Contoh: `max(quantile_over_time(0.75, … \| logfmt \| type="web-vitals" \| unwrap … [..]))`, `topk(30, sum by (page_url) (count_over_time(…)))`. `logs-api.md`: "Other aggregators, offsets and `unwrap` remain outside this subset". | `logs_traces.go`, RUM, DBM | M |
| L2 | **Tidak dipakai: tidak ada di kode Artemis Insight maupun access log hub (korpus 2026-11-25); tidak dikerjakan kecuali muncul.** **Stage `line_format` dan `label_format`** (dipakai replay mobile dan DBM). Artemis hanya punya `json`, `logfmt`, `regexp`. | | M |
| L3 | **Selesai 2026-11-25.** **Filter label numerik**: `event_data_http_response_status_code >= 400`, `cur < …`, `p >= …`. Artemis mendokumentasikan filter string saja. | | S |
| L4 | **Selesai 2026-11-25** (`[otlp] mapping = "loki"`; 11/12 query sama dengan Loki 3.6.2 ber-`otlp_config` hub, 1 kosong di keduanya). **Mapping atribut OTLP ke label index**: cluster, namespace, pod, container, node, service_name, source, platform, project, env. Sisanya jadi structured metadata, dan `loki.*` dibuang. Artemis bisa dikonfigurasi (`otlp.indexed_resource_attributes`), tapi harus diverifikasi nama labelnya identik. | `artemis-loki-config` | S |
| L5 | **Skala dan performa query**: 2,5 rb baris/dtk, 15 hari ≈ 3,3 miliar baris. Halaman RUM menjalankan `count_over_time(… \| logfmt …)` berulang. Loki memecah query per 10 menit dan menyimpan hasilnya di cache (256 MB). Artemis baru diukur sampai 256 stream. Butuh: pemecahan query, cache hasil, scan budget yang realistis untuk rentang jam–hari. | | L |
| L6 | **Penyimpanan 15 hari** (±93 GB mentah). Sama seperti T5: tier S3 atau bukti kompresi lokal. | | M (kalau berbagi solusi T5) |
| L7 | Retensi runtime dari hub-control (`artemis-loki-runtime`). | | S |
| L8 | **Selesai 2026-11-25.** **Query instant metrik** di `/loki/api/v1/query` (`LokiVector`, 71 query di kode Artemis Insight). Artemis hanya menerima aritmetika konstanta di endpoint instant. | `logs_traces.go` `LokiVector` | S (memakai evaluator range) |
| L9 | **Selesai 2026-11-25 (`[loki_compat]`).** **`detected_level`**: Loki 3.6 membaca level dari baris (`level=`) dan menambahkannya sebagai structured metadata ke setiap stream di hasil. Artemis Insight mengelompokkan `sum by (detected_level)` (halaman log layanan). Artemis tidak punya, jadi setiap hasil stream berbeda label dan pengelompokan per level kosong. | `logs_compare.py` | S |

### 4.4 Profiles (pengganti Pyroscope, ±0,6 GiB)

| ID | Gap | Bukti | Ukuran |
|---|---|---|---|
| **P1** | **Selesai 2026-11-25** (route sudah ada; batas 16 profil per push dinaikkan ke 256, `__delta__` dibuang, label tipe Pyroscope di discovery). **Ingest `push.v1.PusherService/Push`** (Connect, dipakai agent Artemis). | `artemis-sensor` | S–M |
| P2 | **Selesai 2026-11-25** (+ `wall`, `offcpu`). **Tipe profil block/mutex** (`block:delay:nanoseconds:contentions:count`, dipakai Artemis Insight). Artemis hanya mendukung CPU, off-CPU, allocation, live heap, goroutine, threadcreate. | | S |
| P3 | API query yang dipakai (`SelectMergeStacktraces`, `SelectSeries`, `LabelNames`, `LabelValues`, `ProfileTypes`) | ✅ sudah ada | — |
| P4 | Retensi runtime dan disk guard (`pyroscope.env`: high 85%, low 75%, 360h). | `artemis-hub-settings` | S |

### 4.5 Platform dan operasional

| ID | Gap | Ukuran |
|---|---|---|
| X1 | **Helm chart Artemis** yang menyatu dengan chart `artemis-hub` (values, PVC, NetworkPolicy, upgrade dan rollback). Artemis hari ini punya profil Kubernetes sendiri, bukan chart hub. | M |
| X2 | **Setting dari hub-control** (retensi per sinyal, guard disk) dipetakan ke Artemis lewat reload config atau admin API. | M |
| X3 | **Alert kesehatan hub ditulis ulang.** Rule `artemis-hub-health` dan `unified-backends` memakai metrik internal Loki/Tempo/VM (mis. `ArtemisHubTraceCompactorBehind`, `ArtemisHubMetricStoreReadOnly`). Butuh padanan dari `/metrics` Artemis. | M |
| X4 | **Backup online.** Artemis hanya punya backup offline (writer harus berhenti). Hub punya alert `UnifiedBackupFailed`/`Missing`. | M |
| X5 | **Restart tanpa kehilangan data.** Hub sekarang RF=1, jadi parity tidak menuntut HA. Tapi restart Artemis tidak boleh menjatuhkan ingest: agent Artemis harus retry. Ini harus diuji: ingest Artemis menjawab 5xx/503 dengan benar, dan agent tidak membuang data. | S |
| X6 | **Repo Artemis belum punya commit dan remote**, dan belum ada image di Harbor maupun pipeline. Sebelum ke cluster, harus ada pipeline build + push image (mengikuti pola `registry.example.com/artemis/*`). | S–M |

## 5. Roadmap development sampai siap

Urutan di bawah mengikuti ketergantungan teknis, bukan urutan migrasi. Setiap
fase selesai dengan tes otomatis di repo Artemis dan laporan bukti di
`docs/development/`, seperti fase 0–9. Hub tidak disentuh di fase mana pun.

### R0 — Fondasi uji (dikerjakan pertama, semua fase bergantung padanya)

- **Baseline commit** dan repo remote (X6). Tanpa ini tidak ada titik aman,
  dan pekerjaan Codex bisa tertimpa tanpa jejak.
- **Korpus query hub**: semua query yang dikirim Artemis Insight (dari kode
  `observability/artemis` dan dari access log `artemis-query-proxy`, dibaca
  read-only lewat `kubectl logs`), ditambah rule vmalert. Setiap query
  disimpan sebagai template dengan parameter contoh, dikelompokkan per
  halaman Artemis Insight.
- **Generator beban "profil hub"**: data sintetis dengan bentuk label hub
  (cluster/namespace/project/env/service, nama metrik yang sama, churn
  pod), di tiga skala: kecil (CI), menengah, dan penuh (1,2 jt series,
  160 rb sample/dtk, 2,5 rb baris log/dtk, 600 span/dtk, 50 profil/dtk).
- **Harness banding**: Docker stack yang mengisi data identik ke
  VictoriaMetrics/Loki/Tempo/Pyroscope (versi yang sama dengan hub:
  VM 1.154.1, Pyroscope 1.18.1, Alloy 1.20.1) dan ke Artemis, menjalankan
  korpus ke keduanya, lalu membandingkan hasil dengan toleransi numerik.
  Artemis sudah punya pola ini (`tests/compatibility`); R0 memperluasnya ke
  korpus hub.

Keluaran: angka "berapa persen korpus hub lolos di Artemis" per sinyal. Angka
ini jadi ukuran progres semua fase berikutnya.

**Status 2026-11-25: R0 selesai** untuk korpus, generator skala kecil/menengah,
dan ketiga harness (metrics, logs, traces). **Driver skala penuh pindah ke
R4**: batas engine yang diukur di R0 (100 rb series dan 1 jt titik metrics,
400 rb event logs, 200 rb span traces, semuanya di memori) membuat skala hub
tidak bisa di-ingest sebelum penyimpanan dirombak, jadi driver itu baru
berguna bersama perombakan tersebut.

### R1 — Ingest parity

Artemis menerima semua yang hari ini dikirim ke hub, tanpa penerjemah.

- M2: Remote Write 2.0.
- P1: `push.v1.PusherService/Push`. P2: profil block/mutex.
- M9: proyeksi OTLP metrics "Alloy-compatible" (`exported_job`,
  `exported_instance`, `job="unified-agent"`, `collector_hub`,
  `otel_scope_*`, `le="N.0"`, `target_info` dibuang), sebagai mode
  konfigurasi.
- L4: mapping atribut OTLP logs ke 10 label index hub.

**Selesai bila:** agent Artemis asli (`~/Research/artemis-sensor`) bisa diarahkan
ke Artemis di lab untuk keempat sinyal, dan series/stream/profil yang
tersimpan punya nama dan label identik dengan yang tersimpan di stack
referensi.

**Status 2026-11-25: R1 selesai** untuk metrics (remote write lewat
artemis-rw-bridge), logs dan traces dengan agent asli 0.19.8
(`tests/hub-compare/agent_lab.py`): 508 series, 3 query log, dan 12/12 trace
sama dengan VictoriaMetrics 1.154.1, Loki 3.6.2 dan Tempo 2.8.3. **Profil
dikecualikan dari lab:** profiler agent memakai `perf_event_open` dan unwinder
x86-64, yang tidak jalan di emulasi pada host arm64. Push berbentuk agent
sudah diuji di `profiles_compare.py` (48/48); uji dengan agent asli perlu
host Linux x86-64 dan masuk R5 (X5, uji dengan agent asli).

### R2 — Query parity

- M3, M10: fungsi PromQL yang dipakai (daftar di §4.1), subquery, dan
  semantik MetricsQL (rate/increase tanpa ekstrapolasi, NaN dibuang).
- L1–L3, L8, L9: `unwrap` + `*_over_time`, agregasi `count`/`topk`/`max`,
  `line_format`, `label_format`, filter label numerik, query instant metrik, `detected_level`.
- T1, T7–T9: TraceQL `||`, `=~`, grup bersarang, structural `>>` dan `>`, serta
  parameter search Tempo.

**Selesai bila:** 100% korpus hub lolos di harness banding pada skala kecil
dan menengah.

### R3 — Pipeline APM

- T2: span metrics dan error span metrics, nama/bucket/dimensi/batas identik.
- T3: service graph dengan virtual node DB/peer dan dimensi hub.
- T4: redaksi span (hapus atribut sensitif dengan regex, samarkan literal
  SQL, query string URL, pesan status/exception).
- T6: afinitas trace-ID kalau komponen trace di-shard.

**Selesai bila:** dengan input span yang sama, series `traces_span_metrics_*`,
`traces_errors_*` dan `traces_service_graph_*` dari Artemis sama dengan
keluaran Alloy 1.20.1 dengan config `alloy.apm` hub (selisih ≤ toleransi),
dan tidak ada nilai sensitif dari daftar canary yang lolos ke storage.

### R4 — Skala dan penyimpanan

- M1: metrics engine untuk 1,2 jt series, churn 150 rb/jam, retensi 30 hari.
  Ini pekerjaan terbesar: index di disk/mmap, postings terkompresi,
  penulisan paralel, target ±≤1 B/sample.
- M4, L5: performa query di skala penuh (evaluasi paralel, pemecahan rentang,
  cache hasil, batas memori per query).
- T5, L6: tier object storage S3 (SeaweedFS) untuk traces dan logs, atau bukti
  kompresi lokal yang muat untuk 15–30 hari.

Termasuk **driver beban skala penuh** (dipindah dari R0; generator Rust,
karena generator Python jauh di bawah 156 rb sample/dtk).

**Selesai bila:** generator profil hub skala penuh berjalan minimal 72 jam
(dipercepat untuk retensi) dan target §6 terpenuhi.

### R5 — Siap dioperasikan

- M7, L7, P4, X2: retensi dan guard disk bisa diubah saat jalan (admin API
  atau reload), supaya hub-control nanti bisa mengaturnya.
- M5: vmalert 1.154.1 bisa memakai Artemis sebagai datasource dan
  remote-write target, termasuk `ALERTS`/`ALERTS_FOR_STATE` dan pemulihan
  state setelah restart. Semua rule hub lolos.
- X3: metrik internal Artemis cukup untuk menulis padanan semua alert
  `artemis-hub-health` dan `unified-backends`. Padanan rule-nya ditulis dan
  dites.
- X4: backup online tanpa menghentikan writer.
- X5: restart di bawah beban, agent Artemis retry tanpa kehilangan data
  (dites dengan agent asli).
- X1: helm chart Artemis untuk namespace terpisah, dites di k3s lab.

## 6. Definisi "Artemis siap"

Artemis dinyatakan siap untuk satu sinyal bila **semua** syarat ini terbukti
di lab, dengan bukti tertulis:

1. **Ingest**: menerima format yang dipakai agent Artemis hari ini (R1).
2. **Jawaban**: 100% korpus query hub untuk sinyal itu sama dengan stack
   referensi pada skala penuh (R2, R3).
3. **Beban**: pada skala penuh, RAM, CPU dan disk lebih kecil dari komponen
   yang akan digantikan:

   | Sinyal | Komponen hub yang digantikan | Anggaran RAM (hari ini) |
   |---|---|---|
   | Profiles | Pyroscope | < 0,6 GiB |
   | Traces + APM | Tempo, memcached, alloy-lb, alloy-apm | < 8,4 GiB |
   | Logs | Loki | < 2,4 GiB |
   | Metrics | VM cluster + rw-bridge | < 20 GiB |

4. **Latensi**: p95 query korpus tidak lebih lambat dari stack referensi, dan
   tidak ada query yang melewati 60 detik (batas query-proxy).
5. **Daya tahan**: SIGKILL, disk penuh dan restart di bawah beban tidak
   menghilangkan data yang sudah di-ACK (R5).
6. **Operasi**: retensi bisa diatur runtime, alert kesehatan punya padanan,
   backup online jalan, chart terpasang di k3s lab (R5).

Sinyal bisa siap tidak bersamaan. Urutan yang paling mungkin: profiles, lalu
traces, lalu logs, metrics paling akhir. **Kalau metrics tidak bisa memenuhi
syarat 3**, itu dicatat sebagai hasil, bukan disembunyikan: VictoriaMetrics
tetap dipakai, dan Artemis siap untuk tiga sinyal lainnya.

## 7. Di luar plan ini

- **Migrasi hub** (shadow lewat nginx `mirror`, banding di traffic nyata,
  cutover per sinyal, store lama read-only selama retensi, rollback). Plan
  terpisah, mengikuti prinsip H3/H4 di `ARTEMIS_SENSOR_PLAN.md`, dan baru dibuat
  setelah sinyal pertama siap.
- Collector Azure Monitor sendiri menggantikan Alloy `artemis-azure`.
- Ruler milik Artemis menggantikan vmalert (M5 versi L).
- Target discovery Kubernetes di agent Artemis menggantikan vmagent (M6 versi M).
- **Tumpang tindih RUM**: hub sudah punya `artemis-mobile` (intake RUM web/mobile,
  disimpan sebagai log `source="mobile"`, `kind=…`). `artemis-rum` (fase 10–19,
  dikerjakan Codex) adalah jalur kedua untuk hal yang sama. Perlu diputuskan
  terpisah: `artemis-rum` diteruskan, atau dibekukan dan tenaga dipusatkan ke
  plan ini.

## 8. Risiko

| Risiko | Kendali |
|---|---|
| Metrics Artemis tidak bisa lebih ringan dari VM | Skala diuji di R4 dengan syarat yang jelas; hasil negatif dicatat, VM tetap |
| Korpus query tidak lengkap, ada query dinamis yang terlewat | Korpus dari kode dan dari access log query-proxy (R0) |
| Data sintetis tidak mewakili hub | Generator memakai bentuk label, nama metrik dan churn hasil ukur hub; angkanya dicocokkan ulang ke hub sebelum R4 dinyatakan selesai |
| Label series berbeda, halaman Artemis Insight kosong | M9 dan T2 diuji per nama series dan label set, bukan hanya nilai |
| Pekerjaan Codex di working tree tertimpa | Baseline commit di R0 sebelum perubahan apa pun |
| Upkeep: perbaikan upstream Grafana tidak datang gratis | Diterima sebagai harga, dicatat per fase |
| Dua jalur RUM | Diputuskan di §7 sebelum R0 dimulai |

## 9. Sumber pengukuran

- Workload, `kubectl top`, PVC: namespace `artemis-hub`, 2026-11-24.
- VictoriaMetrics: `/metrics` tiap vmstorage (`vm_cache_entries{type="storage/hour_metric_ids"}`,
  `vm_rows_added_to_storage_total`, `vm_data_size_bytes`), argumen vminsert
  (`-replicationFactor=1`).
- Logs/traces/profiles: `rate(...[1h])` dari metrik distributor Loki/Tempo/Pyroscope
  yang disimpan di VM.
- Konfigurasi: ConfigMap `unified-hub-config` (alloy.apm, alloy.lb, nginx.gateway),
  `artemis-query-proxy`, `artemis-loki-config`, `artemis-tempo-config`,
  `artemis-vmagent-config`, `artemis-vmalert-rules`, `artemis-hub-settings`.
- Query Artemis Insight: `console/services/api/internal/observability/artemis`
  (92 file non-test).
- Kemampuan Artemis: `docs/metrics-api.md`, `docs/logs-api.md`,
  `docs/traces-api.md`, `docs/profiles-api.md`, `COMPATIBILITY.md`,
  `docs/development/series-memory-review.json`, `benchmarks/results/*`.
