# Observability (dipindah dari Artemis Insight)

Modul Observability (pengganti Datadog di atas Artemis) pindah dari
Artemis Insight ke Artemis Insight. Rencana lengkap ada di
`docs/observability/OBSERVABILITY_ARTEMIS_MIGRATION_PLAN.md` (track S).
Sejak 2026-11-13 modul ini hanya ada di Artemis Insight (lihat Status).

## Status

| Langkah | Status |
|---|---|
| S0 kontrak | selesai (tabel di bawah) |
| S1 backend | selesai di branch `development`, **mati secara default** |
| S2 web | selesai: semua grup di menu Observability; Configuration › Observability = Manage Observability |
| S3 salin data | importer di `development`: tarik dari Artemis Insight saat start dan tiap 6 jam |
| S4 jalan paralel | console-dev dengan modul aktif dan sertifikat `CN=console-query` |
| S5 control plane | **live di produksi sejak 2026-11-13 06:33 UTC** (run 1623462): agent dan hub bicara ke Artemis Insight, bukan Artemis Insight |
| S6 pensiun di Artemis Insight | **selesai 2026-11-13**: Artemis Insight hanya punya halaman yang membuka alamat yang sama di Artemis Insight; kode, route dan export-nya dihapus (Artemis Insight `debe8833`), import dimatikan (Configurations `5bef16f`, run 1623564). Artemis Insight satu-satunya rumah modul ini |

## Letak kode

| Path | Isi |
|---|---|
| `services/api/internal/observability/artemis` | query dan analisis Artemis, dipindah utuh (domain + adapter SQL) |
| `services/api/internal/observability/httpapi` | handler HTTP; satu port `CallerResolver` menggantikan sesi Artemis Insight |
| `services/api/internal/observability` | wiring: env, migrasi, lease job latar |
| `services/api/internal/console/observability.go` | sesi Artemis Insight → `Caller` |
| `apps/web/src/observability/` | view, domain, kit dan CSS dari Artemis Insight (import `.ts`/`.tsx`, CSS di bawah `.obs-root`) |
| `apps/web/src/observability/console/` | lem Artemis Insight: tim, peran, grid akses tim |
| `apps/web/src/pages/Observability.tsx`, `ObservabilityAdmin.tsx` | halaman `/observability` (semua peran) dan `/configuration/observability` (admin), di-load lazy |

## Web (S2)

- Semua grup tampil, seperti di Artemis Insight (`visible` di
  `observabilityVisibility.ts` masih bisa membatasi kalau perlu).
- Client memakai axios Artemis Insight (`utils/api`), jadi token dan refresh-nya
  sama dengan halaman lain; base path `/api/v1/observability`.
- Configuration › Observability adalah Manage Observability
  (`ManageAgentsView`): tab Workspaces (workspace, project, plus grid "Team
  access" workspace × tim Artemis Insight, satu registry) dan Health. Clusters, Hub
  dan Install (serta install command, app key dan site di Workspaces) hanya
  muncul saat Artemis Insight adalah control plane; halaman mengetahuinya dari route
  `agent-clusters` yang hanya menjawab saat itu.
- Token warna Artemis Insight hanya berlaku di dalam `.obs-root`
  (`styles/scope.css`), dengan aksen biru Artemis Insight; tidak ada yang bocor ke
  halaman lain.
- Membuat insiden dari Error Tracking/Watchdog belum disambung (tombolnya
  tidak muncul).

API di `/api/v1/observability/*` (nama route di bawahnya sama dengan
Artemis Insight).

## Kontrak S0

| Dari Artemis Insight | Di Artemis Insight |
|---|---|
| sesi + izin `observability` | access token JWT yang sama dengan `/api/*`; setiap user aktif boleh membuka modul |
| peran | `admin` → admin (lihat semua workspace), `operator` → staff (dashboard/view miliknya), `viewer` → guest (baca saja); belum ada leader |
| tim (grant workspace) | `users.team_id` + `team_members.team_id`, id angka Artemis Insight; workspace deny-by-default |
| `observability:siem` | admin saja sampai Artemis Insight punya izinnya |
| tabel `lab_pm.observability_*` | schema `observability`, nama tabel sama |
| `public.audit_events` | `observability.audit_events`, kolom sama |
| OpenBao `Secret()` | env dari Secret Kubernetes |
| on-call StandbyHub di katalog | belum disambung (katalog tanpa petugas) |
| Manage Observability, enrollment, hub-control | dilayani hanya dengan `ARTEMIS_OBSERVABILITY_CONTROL_PLANE=true` (S5); tanpa itu route admin menjawab 503 dan `/api/public/artemis/` tidak dipasang |
| notifikasi monitor | tidak disambung (tetap mati, seperti di Artemis Insight) |

## Mengaktifkan

Tanpa `ARTEMIS_OBSERVABILITY_ENABLED=true` (persis) tidak ada tabel dibuat,
route dipasang, atau job berjalan. Dengan nilai itu:

| Env | Isi |
|---|---|
| `ARTEMIS_QUERY_URL` | default `https://platform.example.com/query/prometheus` |
| `ARTEMIS_QUERY_CLIENT_CERT`, `ARTEMIS_QUERY_CLIENT_KEY` | PEM (atau base64-nya) sertifikat klien dari CA Artemis, `CN=console-query`; CN itu harus ditambahkan ke allowlist query proxy di hub |

- Migrasi: `artemis.AllSchema()` dalam satu transaksi di bawah
  `pg_advisory_xact_lock(74210101)`, saat `ARTEMIS_RUN_MIGRATIONS` aktif.
  Semua statement idempoten dan hanya menambah.
- Job latar: evaluasi monitor dan sinyal SIEM masing-masing hanya jalan di
  satu replica (session advisory lock 74210102/74210103 di koneksi khusus;
  koneksi putus = lock lepas, replica lain mengambil alih dalam 30 detik).
- Sertifikat yang belum ada membuat halaman menjawab 502, bukan proses gagal.

### Salin dari Artemis Insight (S3, sudah mati)

**Sejak 2026-11-13 import mati**: env di bawah dihapus dari values dev dan
produksi, dan Artemis Insight tidak lagi melayani `/api/public/artemis/export`
(404). Kode importer tetap ada tapi tidak jalan tanpa URL; jangan dinyalakan
lagi. Key `OBSERVABILITY_IMPORT_KEY` di variable group 871 dan di Secret
`console-observability` tidak dipakai dan boleh dihapus.

| Env | Isi |
|---|---|
| `ARTEMIS_OBSERVABILITY_IMPORT_URL` | base URL Artemis Insight; kosong = mati |
| `ARTEMIS_OBSERVABILITY_IMPORT_KEY` | `OBSERVABILITY_EXPORT_KEY` Artemis Insight |
| `ARTEMIS_OBSERVABILITY_IMPORT_TEAM_MAP` | `lab=7,network=9`: web team id Artemis Insight = team id Artemis Insight; grant tim yang tidak dipetakan dilewati |

`internal/observability/importer.go` menarik `GET /api/public/artemis/export`
saat start dan tiap 6 jam (satu replica, advisory lock 74210104) lalu
**hanya menambah**: workspace (slug), project (cluster/project), grant,
monitor yang aktif, sinyal SIEM, katalog, SLO, status issue. Yang sudah ada
tidak diubah, jadi edit di Artemis Insight bertahan; hapus di Artemis Insight tidak ikut
menghapus. App key, token enrollment, sertifikat agent dan setting hub hanya
ikut saat Artemis Insight adalah control plane (importer meminta `?control=1`; tanpa
itu bagian `control` diabaikan walau terkirim): hash, serial dan setting, tak
pernah token, kunci atau sertifikat.

### Mobile: crash stacks, debug files and SDKs (S6)

Moved from Artemis Insight on 2026-11-13. Mobile crash stacks are retraced with
R8 mappings and dSYMs, read from each build's pipeline artifacts in git or
from what the SDK's build tooling uploaded (`POST /api/public/artemis/mobile/symbols`,
the app key names the app). The SDKs are served without a login from
`/api/public/sdk/` (Maven feed and the iOS git repository, read-only). The
released SDKs still send to `console.example.com`; the drsecops edge
forwards those two paths here.

| Env | Isi |
|---|---|
| `ARTEMIS_MOBILE_TFS_PAT` (atau `_FILE`) | token git (read: build artifacts, Packaging, Code); tanpa itu stack tetap mentah dan `/api/public/sdk/` menjawab 502 |
| `ARTEMIS_MOBILE_SYMBOLS_DIR` | direktori (volume) untuk file yang di-upload; kosong = upload ditolak |
| `ARTEMIS_MOBILE_TFS_BASE_URL` | default `https://tfs.example.com/tfs` |
| `ARTEMIS_MOBILE_R8_PROJECTS` | opsional, `app=Collection/Project,…` |
| `ARTEMIS_SDK_FEED_URL`, `ARTEMIS_SDK_IOS_GIT_URL` | opsional, sumber SDK |

### Control plane (S5)

**Status 2026-11-13 06:33 UTC: Artemis Insight produksi adalah control plane.**
Edge drsecops (`/etc/nginx/unified/nginx-locations.conf`) meneruskan
`/agent/{enroll,renew,control}` ke `https://console.example.com/api/public/artemis/…`,
`/usr/local/bin/artemis-revoked-sync` mengambil daftar sertifikat yang dicabut
dari Artemis Insight, dan hub (`helm upgrade artemis-hub … --reuse-values --set
hub.control.url=https://console.example.com`, chart 1.6.19) bertanya ke
Artemis Insight. Import (`?control=1`) menyalin 8 cluster, 15 token, 9 sertifikat,
1 baris hub settings dan 1 app key sebelum perpindahan; revisi app list dan
hub settings yang dijawab Artemis Insight sama dengan yang dijalankan hub.
Rollback: pulihkan dua file edge dari backup `*.s5-apply-20261113T063339Z`
(proxy ke `http://10.0.2.11:8085`, Host `console.example.com`),
`nginx -t` lalu reload; `--set hub.control.url=https://console.example.com`;
baru hapus `ARTEMIS_OBSERVABILITY_CONTROL_PLANE` dari values produksi.
Perubahan yang dibuat di Artemis Insight setelah perpindahan tidak kembali ke
Artemis Insight. Secret
`console-observability-control` di-apply server-side: trust bundle melebihi
batas 256 KiB anotasi `last-applied-configuration`.

`ARTEMIS_OBSERVABILITY_CONTROL_PLANE=true` (persis) memasang
`/api/public/artemis/{enroll,renew,control,hub-control}` dan route Manage
Observability. Hanya **satu** aplikasi boleh menjadi control plane: nyalakan
di Artemis Insight hanya bersamaan dengan memindahkan upstream edge
(`/agent/enroll|renew|control`) dan `ARTEMIS_HUB_CONTROL_URL` hub ke Artemis Insight.

| Env | Isi |
|---|---|
| `ARTEMIS_ENROLL_CA_CERT`, `ARTEMIS_ENROLL_CA_KEY`, `ARTEMIS_ENROLL_ROOT_CA`, `ARTEMIS_ENROLL_TRUST_BUNDLE` | CA penandatangan sertifikat agent, sama dengan Artemis Insight |
| `ARTEMIS_HUB_CONTROL_KEY` | kunci hub-control, sama dengan Secret `artemis-hub/artemis-hub-control-key` |
| `ARTEMIS_SENSOR_IMAGE` | opsional, repo image agent untuk daftar rilis |

Setiap nilai di atas boleh juga berupa file lewat `<NAMA>_FILE`. Trust bundle
(root kita plus root publik, ~290 KB) melebihi batas satu nilai environment
Linux (128 KB), jadi di produksi kelimanya file dari Secret
`console-observability-control` yang di-mount di `/etc/console/artemis-control`:
empat dari `vg-console-observability` (`ARTEMIS_ENROLL_CA_CERT_B64`,
`ARTEMIS_ENROLL_CA_KEY_B64`, `ARTEMIS_ENROLL_ROOT_CA_B64`, `ARTEMIS_HUB_CONTROL_KEY`)
dan trust bundle publik dari Configurations
(`Artemis Insight/console-v2/artemis-trust-bundle.pem`). Nilainya sama dengan milik
Artemis Insight (OpenBao `smart-contract/app/console` dan `.env` host).

Di console-dev semua dari variable group `vg-console-observability`
(pipeline membuat Secret `console-observability`).

## Pengujian

```sh
# services/api/
go vet ./...
go test -race ./...
# dengan Postgres sekali pakai (database baru setiap run):
ARTEMIS_TEST_DATABASE_URL=postgres://… \
ARTEMIS_TEST_PG_HOST=… ARTEMIS_TEST_PG_PORT=… ARTEMIS_TEST_PG_USER=… ARTEMIS_TEST_PG_DBNAME=… \
  go test -race -p 1 ./...
```

```sh
# apps/web/
npm ci --ignore-scripts && npm test && npm run build
```

`TestLiveQueries` dan test live lain di `artemis` butuh port-forward ke hub dan
dilewati tanpanya.

## Dokumen rencana dan riwayat

Dipindah dari repo Artemis Insight (`docs/`) pada 2026-11-13 ke
`docs/observability/`. Isinya catatan saat modul masih di Artemis Insight, jadi
path di dalamnya (`internal/artemis`, `apps/web/src/views/Observability*`,
route `/api/console/observability/*`) menunjuk ke Artemis Insight; kodenya
ada di riwayat git Artemis Insight (commit `2d0b9870` terakhir yang memuat
`internal/artemis`). Padanannya di Artemis Insight ada di tabel S0 di atas.

| Dokumen | Isi |
|---|---|
| `OBSERVABILITY_ARTEMIS_MIGRATION_PLAN.md` | perpindahan ke Artemis Insight, track H (hub) dan S |
| `ARTEMIS_SENSOR_PLAN.md` | agent Rust Artemis, fase 0–7 dan hub H1–H4 |
| `ARTEMIS_HELM_INSTALL_PLAN.md` | install agent satu perintah Helm (enrollment token) |
| `OBSERVABILITY_PHASE7_VALIDATION.md`, `OBSERVABILITY_PHASE8_VALIDATION.md`, `OBSERVABILITY_UI_VALIDATION.md` | catatan penerimaan UI |
| `OBSERVABILITY_PHASE11_PLAN.md` … `OBSERVABILITY_PHASE16_PLAN.md` | fase 11–16 (celah Datadog, APM) |
| `APM_SDK_PILOT_PLAN.md` | pilot tracing lewat SDK |
| `OBSERVABILITY_SETUP_PLAN.md` | **Manage Observability › Setup**: satu tempat untuk semua cara kirim data (cluster, auto-instrument, SDK, line of code, web/mobile RUM, database, uptime, Azure) |
| `OBSERVABILITY_MOBILE_RUM_PLAN.md`, `web-rum.md` | mobile RUM dan web RUM (browser kirim ke `intake.example.com/artemis/rum/v1/collect`; FE Node di chart `generic-service` cukup `rum.*`) |
| `OBSERVABILITY_SIEM_PLAN.md` | SIEM: deteksi dan triase sinyal |
| `OBSERVABILITY_WORKSPACES_PLAN.md` | workspace, project dan app key |
| `OBSERVABILITY_TEMPO_SCALEOUT_PLAN.md` | Tempo dipecah per komponen di S3 |
