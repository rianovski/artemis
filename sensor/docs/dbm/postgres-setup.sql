-- Artemis Database Monitoring: PostgreSQL setup, run by the DBA (as Datadog's
-- DBM setup is). Run once per server as a superuser (or the managed
-- service's admin role), then the schema part in EVERY database to monitor.
--
-- Server settings first (postgresql.conf, or the Azure/RDS parameter group),
-- followed by a restart for shared_preload_libraries:
--   shared_preload_libraries = 'pg_stat_statements'
--   compute_query_id = on            -- PostgreSQL 14+
--   track_io_timing = on             -- block read/write time per query
--   track_activity_query_size = 4096 -- whole query text in samples
--   pg_stat_statements.track = all   -- optional: statements in functions too
--
-- What the monitoring user can do: read statistics views (pg_monitor) and ask
-- for an EXPLAIN plan through artemis.explain_statement. It cannot read any
-- application table: EXPLAIN without ANALYZE plans a query and never runs it.

-- 1. The monitoring user (once per server). Choose the password; put the DSN
--    postgresql://artemis_monitor:<password>@<host>:5432/<db>?sslmode=require
--    in the cluster's artemis-integrations Secret, never in the chart values.
--    sslmode=require encrypts without verifying the server's certificate
--    (AlloyDB, Cloud SQL); sslmode=verify-full also verifies it.
CREATE USER artemis_monitor WITH PASSWORD 'CHANGE-ME';
GRANT pg_monitor TO artemis_monitor;

-- 2. In EVERY database to monitor (connect to it first: \c <db>).
CREATE EXTENSION IF NOT EXISTS pg_stat_statements;
CREATE SCHEMA IF NOT EXISTS artemis;
GRANT USAGE ON SCHEMA artemis TO artemis_monitor;
GRANT USAGE ON SCHEMA public TO artemis_monitor;

-- The plan of a normalized statement ($1, $2 ... placeholders), as JSON.
-- Runs as its owner (who can read the application's tables), so the owner
-- must be the DBA's role, not artemis_monitor. Only one SELECT/WITH statement
-- is accepted: no ';', nothing else is prepared or run.
CREATE OR REPLACE FUNCTION artemis.explain_statement(l_query text, l_params integer DEFAULT 0)
RETURNS json
LANGUAGE plpgsql
RETURNS NULL ON NULL INPUT
SECURITY DEFINER
AS $$
DECLARE
  q text := btrim(l_query);
  stmt text := 'artemis_explain_' || pg_backend_pid();
  args text;
  plan json;
BEGIN
  q := regexp_replace(q, ';\s*$', '');
  IF q !~* '^(select|with)\s' OR position(';' IN q) > 0 OR l_params < 0 OR l_params > 100 THEN
    RAISE EXCEPTION 'artemis.explain_statement: only one SELECT or WITH statement';
  END IF;
  PERFORM set_config('plan_cache_mode', 'force_generic_plan', true);
  IF EXISTS (SELECT 1 FROM pg_prepared_statements p WHERE p.name = stmt) THEN
    EXECUTE format('DEALLOCATE %I', stmt);
  END IF;
  EXECUTE format('PREPARE %I AS %s', stmt, q);
  BEGIN
    IF l_params > 0 THEN
      SELECT string_agg('NULL', ',') INTO args FROM generate_series(1, l_params);
      EXECUTE format('EXPLAIN (FORMAT JSON) EXECUTE %I(%s)', stmt, args) INTO plan;
    ELSE
      EXECUTE format('EXPLAIN (FORMAT JSON) EXECUTE %I', stmt) INTO plan;
    END IF;
  EXCEPTION WHEN OTHERS THEN
    EXECUTE format('DEALLOCATE %I', stmt);
    RAISE;
  END;
  EXECUTE format('DEALLOCATE %I', stmt);
  RETURN plan;
END;
$$;
REVOKE ALL ON FUNCTION artemis.explain_statement(text, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION artemis.explain_statement(text, integer) TO artemis_monitor;

-- 3. Check (as artemis_monitor):
--   SELECT count(*) FROM pg_stat_statements;                       -- > 0
--   SELECT artemis.explain_statement('SELECT 1') IS NOT NULL;       -- true
