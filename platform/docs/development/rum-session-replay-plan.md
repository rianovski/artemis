# Artemis: rencana RUM dan session replay

Tanggal rencana: 19 November 2026. Status: **implementasi bertahap berjalan; belum ada fase penuh yang selesai**.
Permintaan pemilik: dukung web, native Android/iOS, React Native, dan Flutter.
Urutan yang ditetapkan pemilik: selesaikan implementasi dan pengujian internal
seluruh platform terlebih dahulu; pilot dilakukan sekali di tahap akhir.
Milestone web/native di tengah pekerjaan hanya untuk validasi internal dan tidak
menjadi pilot pengguna atau rollout per platform.
Dokumen ini memperluas cakupan fase 0–9; penyelesaian fase sebelumnya tidak
menandakan fitur di sini sudah tersedia.

## Hasil yang dituju

Operator dapat menemukan sesi pengguna yang lambat atau bermasalah, melihat
urutan navigasi dan request, membuka error yang sudah disimbolkan, memutar ulang
bagian UI yang didukung, lalu berpindah ke trace backend terkait. Semua jalur
mempertahankan batas tenant/project, pilihan privasi pengguna, dan batas resource.

RUM mencakup performa, error, network, navigasi, interaksi, versi aplikasi,
perangkat/browser, dan korelasi trace. Replay menjadi modul terpisah yang dapat
dinonaktifkan tanpa mematikan RUM. Overview menampilkan perbandingan release,
distribusi performa, error groups, sesi terdampak, dan status sampling/kelengkapan.
Grafana tetap menjadi tempat dashboard dan investigasi; tambahkan app plugin
Artemis untuk session explorer dan player.

## Matriks cakupan

Semua baris berikut masuk roadmap. Status dukungan diterbitkan per SDK, versi,
dan renderer setelah pengujian, bukan satu label universal.

| SDK | RUM yang dibangun | Replay yang dibangun | Bukti wajib |
| --- | --- | --- | --- |
| Web JavaScript/TypeScript | LCP, INP, CLS, FCP, TTFB bila tersedia; SPA navigation, actions, errors, fetch/XHR, resource timing, trace correlation | DOM snapshot, mutations, scroll/pointer/actions, masked inputs, seek/checkpoints | Chrome, Firefox, Safari, Edge; contoh React/Next, Vue/Nuxt, Angular dan Svelte; SSR hanya di sisi browser |
| Android Kotlin/Java | Startup, lifecycle, screen/action, HTTP, exceptions/native crash, ANR/hang dengan provenance, frame timing | Android Views dan adapter Jetpack Compose | Aplikasi release, Views + Compose, device nyata, R8 dan native symbols |
| iOS Swift/Objective-C | Startup, lifecycle, screen/action, URLSession, crash diagnostics, hangs/hitches | UIKit dan adapter SwiftUI | Aplikasi release, UIKit + SwiftUI, device nyata, dSYM yang cocok |
| React Native | JS/native errors, navigation, network, JS/UI stalls, satu session lintas JS/native | Native recorder dengan adapter Fabric/component metadata | Android + iOS, Hermes, navigation, release source maps, custom native component |
| Flutter | Framework/async/isolate errors, native crash, Navigator, HTTP/Dio, build/raster timing | Adapter Dart yang memahami widget/render tree serta jembatan platform views | Android + iOS, release build, obfuscation symbols, native platform view dan custom widget |

Minimum OS dan versi framework dikunci di fase 10 setelah feasibility test.
Kandidat awal pengujian adalah Android API 26+ dan iOS 15+, dengan versi minimum
tersebut tetap harus cocok dengan dependency yang dipilih. CI menyimpan versi
konkret, termasuk Compose, Swift/OS, RN/Hermes dan Flutter/Dart.

Renderer mempublikasikan daftar komponen `supported`, `requires adapter`, dan
`masked placeholder`. Canvas/WebGL, closed shadow DOM, third-party iframe,
SurfaceView, Metal, video/camera, maps, Skia, CustomPainter dan textures tidak
otomatis memperoleh dukungan hanya karena SDK platformnya sudah berjalan.
Sediakan adapter API dan fixture untuk komponen khusus; player menunjukkan bagian
yang tidak terekam. Tidak memakai private OS API atau perekaman seluruh layar
sebagai jalan pintas yang melewati masking.

Alasan adapter terpisah: Compose semantics membawa makna komponen, Flutter
mempunyai pipeline rendering sendiri, dan React Native dapat meratakan native
view tree. Menyamakan semuanya dengan DOM akan menghasilkan replay yang salah.
Rujukan: [Compose semantics](https://developer.android.com/develop/ui/compose/accessibility/semantics),
[Flutter architecture](https://docs.flutter.dev/resources/architectural-overview),
[React Native view flattening](https://reactnative.dev/architecture/view-flattening).

## Arsitektur yang diusulkan

```mermaid
flowchart LR
    W[Web SDK] --> I[artemis-rum: public ingest]
    A[Android SDK] --> I
    S[iOS SDK] --> I
    N[React Native SDK] --> I
    F[Flutter SDK] --> I
    I --> J[Durable session journal + disk-backed indexes]
    I --> B[Replay chunks: local disk]
    J --> O[Bounded projection outbox]
    O --> M[Existing metrics / traces / logs]
    J --> Q[Private session / error / replay API]
    B --> Q
    G[Grafana app plugin + trusted backend adapter] --> Q
    B -. optional tiering .-> R[S3-compatible object store]
```

Satu binary baru, `artemis-rum`, memiliki listener ingest publik serta listener
query/control privat, dengan budget terpisah. Service ini menyimpan event sesi
otoritatif, index sesi, error groups, deduplication dan outbox. Backend Rust yang
ada tetap dipakai untuk agregat metrics dan proyeksi trace/log yang terpilih.
Tidak diperlukan broker atau cluster baru untuk rilis pertama.

Session events disimpan sekali secara kanonis. Jangan menggandakan seluruh
rekaman ke semua backend. Session ID, user ID, raw URL, dan error message tidak
menjadi label metrics. Index pencarian berada di disk dengan cache berbatas;
seluruh sesi yang masih dalam retensi tidak boleh harus dimuat ke RAM.

Replay disimpan sebagai chunk immutable terkompresi, terpisah dari WAL metadata.
Mulai dari filesystem lokal; optional S3-compatible tiering menyusul setelah
commit, retensi dan restore lokal lulus. Web mempertahankan codec rrweb yang
dipin; mobile memakai codec versi sendiri untuk snapshot/diff komponen. Metadata
dan lifecycle sama, representasi visual mengikuti platform.

Gunakan OTLP untuk telemetry standar dan W3C trace context untuk korelasi.
Metadata session/replay memiliki schema versi karena bukan payload OTLP biasa.
SDK web direncanakan sebagai modul TypeScript berbasis instrumentation OTel,
`web-vitals`, dan recorder rrweb terpisah. Evaluasi penggunaan ulang instrumentation
Faro pada spike, tetapi dukungan endpoint Faro tidak diasumsikan otomatis.
Android/iOS mengevaluasi OTel native yang relevan; kontrak Artemis melengkapi
session, consent, delivery dan replay yang belum disediakan komponen terpilih.
Rujukan: [OTel client apps](https://opentelemetry.io/docs/platforms/client-apps/),
[OTel Android](https://github.com/open-telemetry/opentelemetry-android),
[OTel Swift](https://github.com/open-telemetry/opentelemetry-swift),
[web-vitals](https://github.com/GoogleChrome/web-vitals).

App plugin menyediakan overview, session list/filter, timeline, error groups,
release comparison, waterfall dan replay. Gunakan frontend plugin TypeScript
serta adapter backend Grafana tipis untuk pemetaan identitas/project dan akses
Rust API. SDK backend plugin resmi memakai Go; komponen ini hanya integrasi
Grafana, sedangkan ingestion/storage/query tetap Rust. Kredensial layanan tidak
masuk bundle browser. Pemetaan scope ditetapkan server, bukan parameter UI.
Rujukan: [Grafana app authentication](https://grafana.com/developers/plugin-tools/how-to-guides/app-plugins/add-authentication-for-app-plugins),
[backend plugin](https://grafana.com/developers/plugin-tools/how-to-guides/app-plugins/add-backend-component).

## Kontrak data dan delivery

Identitas minimum: tenant dari credential, project/application/environment,
release/build ID, SDK/schema version, session, producer stream, view, action,
event/batch ID, trace/span ID opsional, client wall time, monotonic offset, dan
server receipt time. Anonymous identity acak; tidak memakai fingerprint perangkat.
Perpindahan user/logout mereset konteks dan buffer agar sesi akun tidak tercampur.

Replay menambahkan epoch/segment, sequence range, checkpoint dependency, codec,
checksum, compressed/decoded size, capture quality dan gap reason. Tab browser
dan proses/device berbeda memiliki stream sendiri; tidak mengklaim urutan global
yang presisi dari wall clock klien. Kebijakan multi-tab, background dan inactivity
dibakukan sebagai state machine sebelum SDK dibuat.

1. Validasi schema/authorization serta batas request, decoded bytes, event count,
   depth, cardinality, session age dan kuota disk sebelum commit.
2. Tulis replay ke temporary file privat, sync, publish atomik dengan identifier
   dari server, lalu sync direktori.
3. Commit metadata chunk, perubahan event/index, dedup dan outbox intent sebagai
   satu transaksi yang dapat dipulihkan; sync sebelum memberi receipt.
4. Success berarti dapat dipulihkan dari durable storage node ini. Tidak berarti
   direplikasi atau semua proyeksi sudah tersedia.

`Journal::append_batch` saat ini dapat memulihkan prefix setelah write gagal,
sehingga beberapa frame terpisah bukan transaksi atomik. Fase 11 harus memilih
satu bounded commit frame atau transaction marker yang diuji. Chunk tanpa commit
menjadi orphan untuk GC; metadata yang terlihat tidak boleh menunjuk chunk yang
belum durable. Lihat [storage saat ini](../../crates/artemis-storage/src/lib.rs).

Dedup lookup key mencakup tenant/project/session/stream/epoch/batch ID. Digest
disimpan sebagai nilai pembanding, bukan bagian key. Pengiriman ulang identik
mengembalikan receipt yang sama; isi berbeda untuk ID sama ditolak. Receipt membawa
accepted ranges dan contiguous sequence. Hilangnya
snapshot atau mutation ditampilkan sebagai gap sampai checkpoint baru tersedia.
SDK memakai retry terbatas, jitter, `Retry-After`, batas offline age, queue byte
cap/TTL dan drop counters. Aplikasi tetap berjalan ketika observability gagal.

Outbox memberi at-least-once delivery. Agregat memakai identitas bucket stabil
agar retry tidak menambah counter dua kali; exact session/error counts berasal
dari RUM store. Backlog dibatasi dan lag terlihat. Outage salah satu backend
tidak membatalkan data sesi yang sudah diakui.

## Privasi dan keamanan sebagai syarat rilis

- **Public SDK key hanya untuk ingest.** Key dapat disalin dan bukan secret.
  Pisahkan dari credential gateway/backend saat ini. Server menentukan project;
  body/header tidak dapat menggantinya. Bootstrap session menghasilkan capability
  ingest berumur terbatas; mengetahui session ID tidak memberikan hak tulis/baca.
  Offline-start/reconnect harus punya mapping ID yang konsisten dan tidak boleh
  menerbitkan ulang capability sesi lama hanya bermodal public key.
- **CORS bukan autentikasi.** Web memakai exact-origin allowlist, preflight terbatas,
  `Vary: Origin` dan tanpa cookie credentials. Mobile memakai policy/key terpisah.
  Origin atau bundle ID tidak membuktikan aplikasi asli. Terapkan batas global,
  project, session, bootstrap dan IP dengan trusted-proxy policy.
- **Consent RUM dan replay terpisah.** Default tidak memasang recorder sebelum
  aplikasi mengaktifkannya sesuai pilihan pengguna. Masking berlaku sebelum
  masuk memory ring, disk, crash breadcrumbs atau network. Buffer sebelum error
  tidak boleh berisi rekaman mentah yang baru disanitasi saat upload.
- **Mask text/input secara default.** Password, token, cookies, clipboard,
  request/response body dan header sensitif tidak direkam. URL dibersihkan dari
  query/fragment dan identifier; gunakan route patterns untuk agregasi. Sanitasi
  juga berlaku pada error strings, DOM attributes, mutations dan native metadata.
  Area sensitif diblokir seluruhnya; allowlist konten aman harus eksplisit.
- **Revocation menghentikan producer dan retry.** Callback yang sedang berjalan
  memeriksa consent generation. Perubahan policy yang lebih ketat membuang buffer
  lama. Data yang sudah sampai ke server memakai alur deletion tersendiri.
- **Reader scopes baru:** `rum:read`, `replay:read`, `privacy:erase`, `symbols:write`
  dengan tenant/project. Keyring sekarang hanya tenant/read/write; perlu perluasan
  teruji untuk lookup, cache, export, chunk download dan correlation links.
- **Player terisolasi.** Render replay dalam sandbox/origin terpisah dengan CSP
  ketat. Recorded scripts, handlers, forms dan URL aktif tidak dijalankan. Tidak
  melakukan backend fetch URL yang datang dari rekaman. Mulai dengan asset
  placeholder atau asset yang telah diotorisasi; tidak membocorkan sesi ke server
  gambar/font pihak ketiga. Canvas rrweb tetap mati pada baseline karena mode
  replay canvas mengubah proteksi sandbox. Lihat [rrweb canvas](https://github.com/rrweb-io/rrweb/blob/main/docs/recipes/canvas.md).
- **Source maps/symbols privat.** Upload melalui CI credential terpisah, cocokkan
  tenant/project/release/build/debug ID, batasi parser/decompression dan tolak
  path traversal. Tidak mengambil source map dari URL stack trace secara otomatis.

Retensi event, replay dan agregat dapat berbeda. Delete membuat tombstone durable
yang segera menutup akses, membatalkan outbox terkait dan menang terhadap retry
atau upload terlambat. Purge fisik meliputi journal/checkpoint, chunks, indexes,
caches dan proyeksi; status penghapusan membedakan access blocked dan purge complete.

Backend lama belum mempunyai selective erase per session. Karena itu detail
identifying tetap di RUM sampai deletion propagation untuk proyeksi tersebut
selesai; agregat tanpa identifier dapat diproyeksikan lebih dahulu. Retensi saja
tidak boleh dilaporkan sebagai penghapusan sesi yang sudah selesai.

Backup RUM memerlukan checkpoint konsisten, manifest blob/checksum dan GC pinning;
tool backup lama hanya mencakup journal. Deletion ledger terbaru beserta penanda
versinya harus durable secara terpisah dari snapshot data yang akan di-restore.
Restore memperoleh dan memverifikasi ledger terkini sebelum ready; jika tidak
tersedia, service tetap tidak melayani data hasil restore. Ledger di dalam backup
lama saja tidak cukup untuk mempertahankan penghapusan yang terjadi sesudah backup.
Backup inventory/expiry dan salinan remote masuk status purge; jangan
mengklaim physical erasure selesai sementara salinan itu masih ada. Encryption at
rest, key management, credential rotation, audit akses dan artifact signing masuk
deployment contract sebelum pilot akhir pada fase 19.

## Tahapan implementasi

Fase 10–13 dan 15 sudah memiliki implementasi awal; belum ada fase penuh yang selesai.
Lihat [progres, bukti pengujian, dan batas implementasi](rum-progress.md).
Fase 14 dan 16–19 masih **planned**. Android/iOS dapat dikerjakan paralel dengan
web setelah kontrak dasar stabil. Feasibility replay semua renderer dimulai pada
fase 10 agar risiko mobile tidak baru ditemukan di akhir.
Fase 10–18 berisi implementasi, pengujian internal dan persiapan artifact.
Pilot pada fase 19 baru dimulai setelah seluruh cakupan fase 10–18 selesai;
tidak ada pilot web atau pilot per SDK di tengah development.

| Fase | Deliverable | Ketergantungan | Kriteria selesai |
| --- | --- | --- | --- |
| **10 — Baseline dan kontrak** | Tindak lanjut security audit; ADR RUM/session/replay; privacy state machine; schema dan version matrix; fixture apps; spike Views/Compose/UIKit/SwiftUI/Fabric/Flutter; dependency/license inventory | Source Artemis saat ini | Spike menunjukkan capture dan masking komponen dasar tiap renderer; budget/baseline tercatat; keputusan package/index/codec dipin. Temuan security punya penyelesaian yang terdokumentasi sebelum rilis publik |
| **11 — RUM core dan ingest publik** | `artemis-rum`, project/public key/session capability, CORS/TLS/quotas, session journal, disk indexes, dedup/outbox, reader scopes, deletion ledger dan restore | 10 | Dua tenant dan dua project lulus negative authorization; malformed/compressed flood terbatasi; setiap receipt bertahan setelah crash; retry tidak menggandakan sesi |
| **12 — Web RUM** | SDK TS modular, browser performance, navigation/actions, errors, network metadata, trace context allowlist, consent, sampling, lifecycle/offline limits | 10–11 | SPA/reload/back-forward/bfcache/multi-tab diuji; sentinel secrets tidak keluar; klik → HTTP → trace backend terbukti; metric yang tidak tersedia ditandai missing, bukan nol |
| **13 — Session explorer dan error intelligence** | Grafana app plugin, project scopes, overview/timeline/waterfall, grouping error, release regression, source-map upload/symbolication, stable deep links | 11; memakai fixture dari 12 | Pengguna menemukan error → sesi → trace; viewer tanpa `replay:read` tidak mendapat chunks; artifact salah build menjadi unresolved, tidak menghasilkan stack palsu |
| **14 — Web session replay** | rrweb adapter, client masking, bounded pre-error buffer, chunks/checkpoints, player/seek, quality/gap markers, retention/deletion | 11–13 | Replay browser fixtures cocok untuk DOM yang didukung; tidak mengeksekusi script atau egress dari rekaman; missing/reordered chunks tertangani; revoke/delete/restore lolos. Milestone integrasi web internal |
| **15 — Native Android dan iOS RUM** | SDK Kotlin/Swift, lifecycle/startup/screens/actions/network, error/crash/hang provenance, frame timings, offline queue dan symbols | 10–11; dapat paralel 12–14 | Device fisik Android+iOS dan release builds; account switch/background/relaunch konsisten; consent/masking lolos; symbols cocok build; budget runtime tercatat |
| **16 — React Native dan Flutter RUM** | SDK TS/native dan Dart/native; navigation/network adapters; error dan timing JS/Dart; session/context lintas bridge; symbol pipeline | 15, kontrak bisa dipakai lebih awal | Android+iOS untuk kedua framework; tidak ada double capture; Hermes maps, Dart isolate errors, Flutter build/raster timing dan native crash terhubung ke sesi benar |
| **17 — Replay seluruh mobile** | 17A Views/UIKit, 17B Compose/SwiftUI, 17C RN Fabric, 17D Flutter render/widget/platform-view adapters; shared mobile player codec; custom component API | Spike 10; storage/player 14; SDK 15–16 | Golden fixture dan privacy test tiap renderer; text/input/keyboard/list/recycling/rotation/RTL/dynamic type; batas komponen terlihat di UI; performa di device nyata. Masing-masing subfase punya status sendiri |
| **18 — Integrasi dan hardening seluruh platform** | Load/endurance tests, benchmarks, deletion/restore, optional object tier, remote policy/kill switch, packages/docs, Compose/K8s/Flatcar integration; latihan upgrade/rollback di lingkungan internal | Seluruh fase 10–17, termasuk 17A–17D | Kelima SDK dan semua renderer yang dijanjikan lulus security, privacy, compatibility, durability dan performance gates; support matrix, hasil ukur dan release candidate tersedia. Tidak ada rollout pengguna pada fase ini |
| **19 — Pilot akhir** | Jalankan release candidate seluruh platform pada lingkungan pilot, observasi workload nyata, verifikasi operasi dan perbaiki temuan sebelum keputusan rilis | Fase 10–18 selesai seluruhnya | Jalur RUM → sesi → replay → trace diuji pada web, Android, iOS, RN dan Flutter; masking/consent, resource use, quota, recovery serta rollback tervalidasi; temuan pilot yang menghalangi rilis ditutup dan hasil direkam |

Phase 10 memasukkan [temuan security terbaru](../security/review-2026-11-19.md):
migrasi/review dependency `chrono` beserta rantai parser, evaluasi exception
`bincode`, triage image findings, dan build ulang artifact yang memuat perbaikan
parser/file-log. Prototipe RUM boleh berjalan paralel; release gate tidak boleh
dianggap hijau berdasarkan scan lama.

## Crash, symbols dan renderer yang tidak boleh disamakan

Android Java/Kotlin exception, native fatal signal, suspected UI hang, dan
OS-confirmed ANR memiliki sumber berbeda. iOS crash diagnostics dan hang reports
tidak seluruhnya real time. Flutter framework, async, child isolate dan native
crash adalah jalur terpisah; RN JS failure perlu dikorelasikan dengan native
failure agar tidak dihitung dua kali. OS kill atau aplikasi yang tidak pernah
dibuka lagi tidak memberi jaminan upload. Simpan provenance dan confidence.

Artifact pipeline harus menerima web source maps, Metro/Hermes maps, Android
R8/ProGuard mappings dan native ELF symbols, iOS dSYM, serta Flutter split-debug
info. Pemilihan berdasarkan build identity/architecture, bukan filename saja.
Error tanpa artifact tetap tersimpan sebagai unresolved dan dapat diproses ulang.
Rujukan: [Android exit information](https://developer.android.com/reference/android/app/ApplicationExitInfo),
[Apple MetricKit](https://developer.apple.com/documentation/MetricKit),
[Flutter error handling](https://docs.flutter.dev/testing/errors),
[RN release debugging](https://reactnative.dev/docs/debugging-release-builds),
[Flutter symbols](https://docs.flutter.dev/deployment/obfuscate).

## Efisiensi yang harus dibuktikan

Strategi: module loading opsional, snapshot + diff, bounded batching, compression
di luar UI thread, inactivity pause, deterministic session sampling, queue TTL,
disk/memory quota dan backpressure. Pengambilan state UI mungkin perlu UI thread;
batasi waktu traversal dan pindahkan encoding/compression/I/O keluar darinya.
Tidak ada Rust/WASM runtime wajib di browser/mobile hanya demi menyeragamkan bahasa.

Replay mati secara default sampai dikonfigurasi. Saat pilot akhir fase 19,
mulai dengan sampling rendah, misalnya 1% sesi setelah consent, lalu ukur.
Selama development, gunakan fixture internal dengan sampling yang dikontrol untuk
menguji seluruh jalur. Error-trigger promotion hanya
memakai prebuffer yang sudah disanitasi dan dibatasi. Jika budget habis, kurangi
replay sebelum event error prioritas, sambil melaporkan drop dan gap. Sampling
probability dan policy version ikut data; dashboard tidak menyajikan biased sampled
counts sebagai jumlah seluruh pengguna.

**Angka berikut target awal, bukan hasil benchmark atau jaminan.** Fase 10 membekukan
fixture dan perangkat, lalu mengubah target hanya dengan alasan dan hasil ukur
yang dicatat. Lulus budget tidak boleh dicapai dengan menyembunyikan event loss.

| Pengukuran tambahan terhadap aplikasi tanpa SDK | RUM saja | RUM + replay |
| --- | --- | --- |
| Startup p95 pada fixture release | ≤10 ms | ≤20 ms |
| CPU foreground rata-rata pada workload tetap | ≤1 percentage point | ≤3 percentage points |
| Working memory p95 | ≤5 MiB | ≤20 MiB |
| Janky-frame ratio | ≤0,5 percentage point | ≤1 percentage point |
| Energi pada workload device yang sama | ≤2% tambahan | ≤5% tambahan |

Target bundling web: core RUM ≤60 KiB gzip; tracing/replay sebagai optional chunks
yang diukur terpisah, bukan menyembunyikan ukurannya dari total. Candidate hard cap
queue mobile: 20 MiB telemetry dan 50 MiB replay; pre-error memory buffer 20 detik
atau 2 MiB, mana yang tercapai lebih dahulu. Semua cap dapat diperkecil per project;
permission/privacy policy lokal tidak boleh dilonggarkan remote config.

Ukur tiga mode aplikasi yang sama: SDK off, RUM only, RUM + replay. Pakai physical
devices low/mid/high tier, minimum/current OS, refresh rate berbeda, weak network,
background/resume dan thermal pressure. Catat p50/p95/p99, bytes/session-minute,
CPU/capture, dropped events, gap duration, battery uncertainty, dan versi/build.
Bandingkan konfigurasi yang setara dengan baseline upstream yang dipin; tidak
mengklaim Artemis lebih efisien sebelum hasil tersedia.

Backend benchmark awal: 100 ribu sesi/hari, 100 event/sesi, replay 10% selama
10 menit, dengan simulasi peak 10× serta dua tenant. Target benchmark internal yang perlu
dibuktikan: receipt p95 <200 ms dan first-page session search p95 <1 detik pada
node referensi 4 vCPU/8 GiB/NVMe, dengan retensi dataset penuh. Catat kondisi ketika
target gagal; single-node durability tidak sama dengan high availability.

Model kapasitas:

`bytes/day = sessions × events/session × stored_bytes/event + sessions × replay_fraction × recorded_seconds × compressed_bytes/second`

Contoh asumsi, **bukan hasil Artemis**: 100 ribu sesi, 100 event × 300 B,
10% replay × 600 detik × 5 KB/detik menghasilkan 3 GB event + 30 GB replay/hari.
Retensi event 30 hari dengan overhead index 25% dan replay 7 hari memerlukan
sekitar 322,5 GB; headroom 40% menjadi sekitar 450 GB, belum termasuk backup,
outbox dan salinan backend. Benchmark harus mengukur ulang compression ratio,
index overhead, fsync, compaction dan retention secara bersamaan.

## Pengujian dan kriteria rilis

| Area | Bukti yang disimpan |
| --- | --- |
| Privacy | Canary secrets di text/input/URL/error/image/custom component tidak ditemukan pada serialized buffer, disk, wire, storage atau player; consent off/revoke, logout dan stricter-policy transition |
| Authorization | Dua tenant × dua project × seluruh role; replay direct URL, cache, symbols, export dan trace links tidak melewati scope; forged origin/IP tidak menjadi identitas tepercaya |
| Durability | SIGKILL/ENOSPC pada setiap titik publish/commit; acknowledged data tetap ada; visible references selalu valid; orphan GC tidak membuang data live |
| Retry dan playback | Duplicate/conflict/reordering, offline restart, concurrent tabs, corrupt chunk, unknown codec, missing checkpoint; gap terlihat dan recovery deterministik |
| Player | Recorded script/SVG/forms/CSS URL/network beacon tidak dapat mengeksekusi atau mengakses UI induk/network; mutation ekstrem tidak membekukan viewer |
| Deletion | Delete bersamaan upload/projection; restart; restore backup sebelum deletion; tombstone tetap berlaku dan purge status jujur |
| Platform | Golden UI fixtures tiap renderer, release crash/error fixtures, symbol mismatch, browser/device/framework version matrix |
| Efficiency | Runtime/bundle/network/energy measurements di atas, termasuk event loss dan sampling; peak load bersamaan retention/backup |
| Operations | Dependency/image scan, SBOM, signed SDK/plugin artifacts, install/upgrade/rollback, key rotation, kill switch, quota alerts dan backup/restore diuji internal pada fase 18; rollout pengguna hanya pada pilot akhir fase 19 |

Gunakan remote policy yang versioned dan terbatas pada sampling/budget/disable,
tanpa remote executable code. Kebijakan lokal yang lebih ketat selalu menang.
Kill switch bukan janji instan untuk device offline; callback serta TTL yang
terlihat menentukan kapan konfigurasi diterapkan.

## Milestone dan perkiraan usaha

Estimasi ini untuk perencanaan, bukan tanggal janji. Asumsi lima engineer:
Rust/backend, web/Grafana, Android, iOS, dan Flutter/cross-platform, dengan QA serta
security review bersama. React Native dikerjakan lintas web/native. Perangkat
Android/iOS fisik dan lingkungan build/signing macOS diperlukan. Angka dihitung
dari awal pekerjaan, dengan fase paralel, bukan dijumlahkan per baris.

| Milestone | Hasil | Kisaran awal |
| --- | --- | --- |
| M0 | Kontrak, feasibility semua renderer dan baseline | 2–3 minggu |
| M1 | Integrasi web internal: RUM + error/session explorer + replay + trace correlation | 10–14 minggu |
| M2 | Implementasi dan validasi internal RUM di web, Android, iOS, RN dan Flutter | 16–24 minggu |
| M3 | Seluruh implementasi RUM/replay, renderer yang dijanjikan, pengujian internal dan release candidate semua SDK selesai | 28–40 minggu, belum termasuk pilot akhir |
| M4 | Pilot akhir seluruh platform dan penyelesaian temuan pilot | Setelah M3; durasi ditetapkan menurut lingkungan dan hasil pilot |

Risiko jadwal terbesar: Compose/SwiftUI/Flutter replay, masking custom components,
physical-device performance, symbolication dan selective deletion lintas store.
Kalibrasi ulang kisaran setelah M0. Satu engineer berurutan membutuhkan waktu
lebih panjang; banyak agent AI tidak menggantikan bukti device dan privacy tests.

## Paket kerja pertama

1. Buat ADR kontrak session/public ingest, commit/deletion, dan replay codecs.
2. Siapkan lima aplikasi fixture, dengan Views/Compose dan UIKit/SwiftUI sebagai
   variasi renderer, memakai user data sintetis serta privacy canaries.
3. Jalankan spike recorder/masking masing-masing renderer dan baseline SDK-off;
   simpan hasil, failure cases serta dependency/license decisions.
4. Bekukan schema, minimum version matrix, target resource dan acceptance fixtures.
5. Bangun satu vertical slice web: event → durable session → query → Grafana;
   validasi dengan fixture internal dan paralelkan native SDK setelah kontrak
   tersebut stabil. Lanjutkan seluruh implementasi sampai fase 18 selesai sebelum
   menjalankan pilot akhir.

Struktur yang direncanakan: `services/artemis-rum/`, `sdk/web/`, `sdk/android/`,
`sdk/ios/`, `sdk/react-native/`, `sdk/flutter/`, `plugins/artemis-rum-app/`,
`tests/rum/`, `tests/replay/` dan `benchmarks/rum/`. Nama direktori bukan deliverable;
tidak membuat scaffold kosong atau menandai fase selesai tanpa bukti.
