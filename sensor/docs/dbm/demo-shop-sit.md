# Database Monitoring: DemoShop SIT (`shopm-demo-shopv2-sit`)

PostgreSQL di `10.0.3.11:5432`, dipakai service demo-shopv2 (booking,
inbound, content-apps, cms, cms-synchronization, …). Cluster demo-shop-dev
sudah bisa menjangkau port ini (dicek 2026-11-16 dengan `pg_isready`).

## Untuk DBA

Sama seperti setup Datadog DBM: satu user monitoring, satu schema dan
satu function per database. User ini **tidak bisa membaca tabel aplikasi**.
EXPLAIN tanpa ANALYZE hanya merencanakan query dan tidak menjalankannya.

1. Setting server (`postgresql.conf`, lalu restart karena
   `shared_preload_libraries`):

   ```
   shared_preload_libraries = 'pg_stat_statements'
   compute_query_id = on
   track_io_timing = on
   track_activity_query_size = 4096
   ```

2. Jalankan [`postgres-setup.sql`](postgres-setup.sql) sebagai superuser:
   - bagian 1 sekali per server (user `artemis_monitor`; ganti `CHANGE-ME`
     dengan password sendiri);
   - bagian 2 di **setiap** database yang mau dimonitor (`\c <db>` dulu).

3. Kirim DSN ke tim platform lewat jalur rahasia, **bukan** chat atau
   email biasa:
   `postgresql://artemis_monitor:<password>@10.0.3.11:5432/<db>?sslmode=prefer`

## Untuk tim platform (setelah DSN diterima)

1. Simpan DSN di Secret `artemis/artemis-integrations`, key
   `DemoShop_SIT_PG_DSN` (tambahkan key, jangan timpa `LAB_PG_DSN`).
2. Tambahkan instance di values chart cluster demo-shop-dev:

   ```yaml
   agent:
     modules:
       integrations: true
     integrations:
       postgres:
         - name: demo-shop-sit
           dsnEnv: DemoShop_SIT_PG_DSN
           namespace: demo-shop
   ```

3. `helm upgrade` dengan chart terbaru (0.17.3 atau lebih baru).
4. Cek di Artemis Insight → Observability → Databases → `demo-shop-sit` →
   bagian **Setup**: semua check harus `ok`. Kalau ada yang `missing`,
   SQL perbaikannya ditampilkan di sana.
