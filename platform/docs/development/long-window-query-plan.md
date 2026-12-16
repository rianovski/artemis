# Rencana: query jendela panjang (7 hari) di metrics querier

Status: **A selesai** (metrics 0.2.124, 2026-12-05). B ditunda: query SLO 7 hari
multi-selector (4 selector unik, auth-prod) diukur ulang 0,76–0,92 s
(sebelumnya median 1,99 s, maks 3,0 s), sudah di bawah ambang 1 s.

## Masalah (diukur 2026-12-05)

Log slow query (0.2.121, `ARTEMIS_SLOW_QUERY_SECS=1`) menunjukkan panel
Artemis Insight 7 hari paling lambat di antara query manusia: 2–3,3 detik, contohnya
SLO per span:

```
clamp(1 - sum by (service_name) (sum by (service_name, span_name)
  ((60 * sum_over_time(artemis:span_duration_bucket:rate1m{...,le="0.5"}[168h])))
  unless ... le="+Inf" [168h] ... le="10.0" [168h] ...), ...)
```

- Satu `sum_over_time(<selector rollup>[168h])` untuk satu project: 0,54 s,
  ~600 series × ~10.080 sampel (1 menit).
- Query panel punya 5–6 selector seperti itu; querier mengevaluasinya
  **satu per satu**, masing-masing satu fan-out ke 6 ingester. 6 × 0,5 s ≈ 3 s.
- Pushdown yang ada (`thin.rs`) hanya untuk counter (`rate`, `increase`, …)
  dan `max/min_over_time`. `sum/count/avg_over_time` masih mengirim semua
  sampel.

## Pilihan

### A. Ambil selector satu query secara paralel (disarankan dulu)

Sebelum evaluasi, kumpulkan semua selector (matcher + rentang waktu +
cut) dari AST, buang yang sama persis, lalu jalankan `select_*`
bersamaan (batas paralel mis. 4). Evaluasi memakai hasil yang sudah ada.

- Data yang dibaca sama persis: tidak ada risiko hasil beda.
- Query 6 selector: ~3 s → ~0,6–1 s (dibatasi ingester paling lambat).
- Batas memori querier tetap berlaku (reserve per hasil); jumlah paralel
  dibatasi supaya puncak memori tidak 6×.
- Generik: semua query dengan banyak selector (SLO, burn rate, ratio)
  ikut cepat.

### B. Pushdown `sum/count/avg_over_time` (berikutnya)

Ingester mengirim per series per sel (mis. 1 jam) `(sum, count, ts
pertama, ts terakhir)` alih-alih semua sampel; querier menyusun jendela
dari sel.

- Transfer turun ~60× untuk rentang 7 hari.
- Sulit di RF=2: dua replika bisa beda isi sel bila salah satunya pernah
  ketinggalan data. Aturan: per (series, sel) ambil replika dengan
  `count` terbesar. Perlu tes khusus (replika bolong, tepi jendela,
  stale NaN, `offset`).
- Hanya sah bila tepi jendela jatuh di batas sel, atau sel di tepi
  dikirim utuh (seperti `HEAD`/tepi di `thin.rs`).

### C. Rollup 5 menit untuk panel 7 hari

Recording rule tambahan + ubah query Artemis Insight. Paling cepat, tapi perlu
mengubah repo Artemis Insight (aturan: tanya dulu) dan menambah series.

## Urutan yang diusulkan

1. A, dengan tes: hasil query multi-selector identik dengan evaluasi
   berurutan; batas memori tetap ditolak dengan benar.
2. Ukur ulang dengan log slow query; kalau panel 7 hari masih > 1 s,
   lanjut B.
