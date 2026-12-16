-- Artemis Database Monitoring: SQL Server setup, run by the DBA (as Datadog's
-- DBM setup is), with sqlcmd or SSMS as a sysadmin. SQL Server 2016 or newer.
--
-- What the monitoring login can do: read the server's state (DMVs: sessions,
-- requests, waits, query statistics, cached plans) and object metadata
-- (table names and sizes). It cannot read any application row: plans come
-- from the plan cache, nothing is executed or explained.
--
-- Nothing to change in the server's configuration.

-- 1. The monitoring login. Choose the password; put the DSN (ADO form)
--      server=tcp:<host>,1433;user=artemis_monitor;password=<password>;database=<db>;encrypt=true;TrustServerCertificate=false
--    in the cluster's artemis-integrations Secret, never in the chart values.
--    (encrypt=true with the server's certificate verified; TrustServerCertificate=true
--    only for a server with a self-signed certificate.)
USE master;
CREATE LOGIN artemis_monitor WITH PASSWORD = N'CHANGE-ME', CHECK_POLICY = ON;

-- 2. What it reads.
GRANT VIEW SERVER STATE TO artemis_monitor;     -- DMVs: sessions, requests, waits, query stats, plans
GRANT VIEW ANY DEFINITION TO artemis_monitor;   -- table names, statement text of procedures
GRANT CONNECT ANY DATABASE TO artemis_monitor;  -- table sizes in every database (metadata only)

-- Azure SQL Database (no server-level permissions there): in each database,
--   CREATE USER artemis_monitor WITH PASSWORD = N'CHANGE-ME';
--   GRANT VIEW DATABASE STATE TO artemis_monitor;
--   GRANT VIEW DEFINITION TO artemis_monitor;
