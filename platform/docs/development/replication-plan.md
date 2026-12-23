# Rencana RF=2 untuk traces, logs dan profiles

Status: **selesai 2026-12-05**. Live di hub: logs RF=2 (0.2.116), profiles
RF=2 (0.2.117, `replicated_since_ms` 1796449672000), traces RF=2 (0.2.118,
distributor pindah 1796450363; kini 0.2.123). Diverifikasi: total querier =
separuh jumlah mentah ingester; span metrics/service graph tidak dobel.
Ingester StatefulSet memakai `minReadySeconds: 60` supaya roll tidak pernah
mematikan dua ingester sekaligus. Jangan kembali ke `REPLICATION=1`: querier
RF=1 akan menghitung salinan RF=2 dua kali.

Draft awal 2026-12-05, lanjutan [sharding-plan.md](sharding-plan.md)
(disetujui 2026-12-01: RF=2 untuk semua sinyal). Metrics sudah RF=2 sejak
0.2.3x; traces (0.2.110), logs (0.2.111) dan profiles (0.2.112) jalan RF=1
karena querier-nya belum bisa membuang duplikat. Akibatnya volume satu
ingester hilang = bagian datanya hilang (snapshot `5e0d4a5` hanya menolong
untuk tulis/hapus yang salah, bukan disk yang hilang).

## Kenapa tidak cukup ganti `replication = 2`

Distributor ketiganya sudah bisa kirim ke 2 pemilik (ring yang sama dengan
metrics). Yang rusak ada di sisi baca:

| Sinyal | Yang dobel kalau RF=2 hari ini |
|---|---|
| logs | baris log muncul dua kali; `count_over_time`, `rate`, `bytes_*` dua kali lipat |
| profiles | nilai stack (flamegraph, diff, series) dua kali lipat |
| traces | search mengembalikan trace dua kali (lookup by ID sudah dedup, `cluster.rs:727`); TraceQL metrics dua kali lipat; span metrics APM dibuat oleh tiap ingester, jadi RED metrics dua kali lipat |

Metrics tidak kena karena sample punya identitas (series + timestamp) dan
querier menggabungkan replika per series. Baris log, span dan sampel profil
tidak punya identitas yang murah untuk di-dedup setelah diagregasi.

## Aturan pemilik (owner) saat baca

Querier tidak menggabungkan replika setelah dihitung. Ia memberi tahu tiap
ingester **bagian ring mana yang harus dijawabnya**, supaya tiap kunci
dihitung tepat satu kali:

1. Querier tahu ingester mana yang hidup (sama seperti sekarang: yang
   menjawab; ditambah cek `readyz` yang di-cache beberapa detik).
2. Untuk kunci `k` (stream logs, series profiles, trace ID traces), pemilik
   yang menjawab = **pemilik pertama di urutan ring `owners(k)` yang hidup**.
3. Querier mengirim daftar ingester hidup di request parsial
   (`x-artemis-live: 0,1,2`). Ingester memfilter: hanya kunci yang
   pemilik-jawabnya dirinya. Tanpa header (ingester/querier lama) =
   perilaku sekarang (semua kunci), jadi rollout aman dalam dua arah.
4. Satu ingester mati: kunci yang ia miliki pertama dijawab replikanya;
   tidak ada data hilang dan tidak ada yang dobel. Dua ingester mati yang
   berbagi kunci (RF=2): bagian itu kosong, dan querier menandai jawabannya
   parsial (warning), seperti metrics sekarang.

Filter ini murah: kunci sudah di-hash saat tulis (stream/series/trace ID),
ingester cukup menghitung `owners(k)` dari ring yang sama (config ingester
dapat daftar `ingesters` + `replication`, sama seperti distributor).

## Span metrics APM (traces)

Tiap ingester traces membuat span metrics dari span yang ia terima, dengan
label `artemis_generator=<pod>`. Di RF=2 tiap span diterima dua ingester.
Aturan: ingester hanya membuat span metrics untuk span yang **pemilik
pertamanya dirinya** (urutan ring, tanpa melihat siapa yang hidup).
Kalau pemilik pertama mati, distributor mengantre di spool-nya dan span
metrics untuk bagian itu tertunda sampai ia kembali, tidak hilang dan tidak
dobel. Service graph ikut aturan yang sama.

## Urutan kerja

Satu sinyal per rilis, masing-masing: kode + test ekuivalensi (jawaban RF=2
dengan 3 ingester = jawaban satu store, termasuk saat satu ingester mati),
rilis, lalu `replication = 2` dengan urutan ingester (paham filter, ring
sama dengan querier: fingerprint anggota + replication di header), querier,
baru distributor. **Tidak perlu waktu cutover**: data lama (RF=1) ada di
`owners(k)[0]`, dan pemilik pertama di ring RF=2 sama dengan pemilik RF=1
(ring berjalan searah jarum jam dari hash yang sama), jadi saat semua
ingester hidup pemilik-jawab = tempat data lama. Saat pemilik pertama mati,
bagian lamanya tidak terbaca (sama seperti sekarang), data baru dijawab
replikanya. Querier yang gagal menghubungi ingester (unavailable/timeout)
mengulang ke sisanya dengan daftar hidup yang lebih kecil, selama jumlah
yang mati < replication.

1. **logs** (0.2.116, 2026-12-05): `Snapshot::only` di engine (head dan
   sealed), `x-artemis-live` dari querier, `owner_filter` di ingester. Test
   `replicated_shards_answer_each_stream_once` (semua hidup dan tiap satu
   mati, setengah sealed) dan `querier_asks_again_without_an_unreachable_ingester`.
2. **profiles**: series key; merge stacks/diff/series di querier.
   **Beda dengan logs**: ingester membuang label bernilai kosong dan
   `__delta__` (`normalize_labels`), sedangkan distributor meng-hash label
   mentah, jadi ingester tidak bisa menghitung ulang kunci ring dari label
   yang disimpan. Rencananya:
   - kunci baru = `series_key` dari label yang sudah dinormalisasi;
   - `replicated_since_ms = T` (waktu di masa depan saat deploy) di
     distributor dan ingester. Distributor memilih per profil menurut
     **waktu profilnya** (pprof `time_nanos`), bukan jam dinding: waktu
     >= T ditulis RF=2 dengan kunci baru, waktu < T tetap RF=1 dengan kunci
     lama. Ingester menjawab semua profil dengan waktu < T (satu salinan)
     dan memakai aturan pemilik hanya untuk waktu >= T. Hasilnya tetap
     tepat, termasuk untuk profil yang datang terlambat.
   Dibuat di 0.2.117 (`cluster::place`, `engine::Owned`, logika bersama di
   `artemis_cluster::live`), test `replicated_shards_count_each_profile_once`.
3. **traces**: trace ID; search + TraceQL metrics + span metrics/service
   graph (aturan pemilik pertama). Trace ID tidak diubah ingester, jadi
   seperti logs tidak perlu cutover. Yang sudah aman: lookup by ID dan
   search (dedup trace ID di querier), tag names/values (union). Yang perlu
   kerja (catatan 2026-12-05):
   - **TraceQL metrics dari span mentah**: filter first-live-owner per
     trace ID di `metrics.rs::visit`, sama seperti logs.
   - **Rollup facet per block (`.rlp`, 0.2.100)**: sudah diagregasi per
     menit, jadi tidak bisa difilter per trace. Usul: tambah dimensi
     "daftar pemilik" (`owners(trace_key)`, urutan ring) di tiap baris
     rollup; saat query, ingester hanya menjumlah baris yang
     pemilik-hidup-pertamanya dirinya. Dengan 3 ingester dan RF=2 ada 6
     pasangan, tiap ingester melihat 4, jadi baris rollup naik maksimal
     sekitar 4x (masih kecil, rollup per block puluhan KB). Versi `.rlp`
     dinaikkan; file lama diabaikan (block di-decode seperti sebelum 0.2.100).
   - **Span metrics APM dan service graph (dihitung saat ingest)**: hanya
     dari span yang `owners(trace_key)[0]` = ingester ini. Ingester perlu
     tahu indeksnya sendiri: dari `HOSTNAME` (StatefulSet) yang dicocokkan
     ke URL anggota ring. Pemilik pertama mati: spool distributor
     menahannya, metriknya tertunda, tidak hilang dan tidak dobel.
   - **Answer cache querier/ingester**: kunci cache ikut header
     `x-artemis-live`.
   Dibuat di 0.2.118: `cluster::Membership` (ring + indeks sendiri dari
   `HOSTNAME`), `Share` per read, rollup versi 2 dengan kolom `owners`
   (versi 1 tetap dibaca dan dihitung semua), span metrics/service graph
   hanya dari pemilik pertama, lookup by ID cukup satu pemilik yang
   menjawab. Test `replicated_shards_count_each_trace_once` (dengan rollup,
   semua hidup dan tiap satu mati, plus cek bahwa tanpa aturan hasilnya
   dobel) dan `first_owners_split_span_metrics_once`.

Disk: PVC ingester logs 60Gi (pakai ~1–3%), profiles 30Gi (~1,5%), traces
80Gi (~4%); dua kali lipat masih jauh di bawah guard 85%.

## Yang perlu diputuskan

- Cukup RF=2 di Artemis, atau sekalian ganti PVC ke kelas Longhorn dengan
  replika (lebih mahal, tidak perlu kode)? Rencana ini memilih RF=2 di
  Artemis seperti metrics, sesuai keputusan 2026-12-01.

## An ingester with a hole (0.2.227)

An ingester that was away for longer than the distributors' spools reach, or
that starts on an empty volume, answers as if nothing were missing: a metric
querier takes it for one of the replicas it needs, and a log querier asks it
alone for the streams it owns. Before it comes back, name the hole in
`querier.toml` and restart the queriers:

```toml
[[cluster.holes]]
ingester = "http://artemis-metrics-ingester-3..."  # as in cluster.ingesters
from_ms = 0          # first millisecond that may be missing
# until_ms = ...     # set once its spools are empty again
```

Reads that meet the hole are answered as if that ingester were down: another
one down at the same time fails them, as it did before. Older queriers refuse
the key: change the image first, or both at once.
