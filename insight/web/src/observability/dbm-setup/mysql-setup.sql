-- Artemis Database Monitoring: MySQL 8 setup, run by the DBA (as Datadog's
-- DBM setup is). Run as an admin user with the mysql client.
--
-- Server settings first (my.cnf, or the Azure/RDS parameter group):
--   performance_schema = ON                                   (restart)
--   performance-schema-consumer-events-waits-current = ON     (wait events)
--   performance-schema-consumer-events-statements-history-long = ON
--   max_digest_length = 4096 and performance_schema_max_digest_length = 4096
--                                                             (whole query text)
--   skip_name_resolve = ON      (optional: sessions show the client's address,
--                               not the name its DNS gives; accounts named
--                               by host name then stop matching)
-- The consumers can also be turned on at runtime with
-- CALL artemis.enable_events_statements_consumers(); below.
--
-- What the monitoring user can do: read performance_schema and the server's
-- status (PROCESS, REPLICATION CLIENT), read table sizes through
-- artemis.table_sizes and ask for an EXPLAIN plan through
-- <schema>.explain_statement. It cannot read any application row: EXPLAIN
-- plans a query and never runs it.

-- 1. The monitoring user. Choose the password; put the DSN
--    mysql://artemis_monitor:<password>@<host>:3306/<schema>
--    in the cluster's artemis-integrations Secret, never in the chart values.
CREATE USER IF NOT EXISTS 'artemis_monitor'@'%' IDENTIFIED BY 'CHANGE-ME';
ALTER USER 'artemis_monitor'@'%' WITH MAX_USER_CONNECTIONS 5;
GRANT REPLICATION CLIENT, PROCESS ON *.* TO 'artemis_monitor'@'%';
GRANT SELECT ON performance_schema.* TO 'artemis_monitor'@'%';

-- 2. The artemis schema and its procedures (once per server). Both run as
--    their definer, so run this as the DBA's user.
CREATE SCHEMA IF NOT EXISTS artemis;
GRANT EXECUTE ON artemis.* TO 'artemis_monitor'@'%';

DELIMITER $$
-- Sizes and row estimates of every application table (metadata only; the
-- monitoring user cannot see other schemas' tables in information_schema).
CREATE PROCEDURE IF NOT EXISTS artemis.table_sizes()
    SQL SECURITY DEFINER
BEGIN
    SELECT TABLE_SCHEMA, TABLE_NAME, COALESCE(DATA_LENGTH, 0), COALESCE(INDEX_LENGTH, 0),
           COALESCE(TABLE_ROWS, 0), COALESCE(DATA_FREE, 0)
      FROM information_schema.TABLES
     WHERE TABLE_TYPE = 'BASE TABLE'
       AND TABLE_SCHEMA NOT IN ('performance_schema', 'information_schema', 'mysql', 'sys', 'artemis')
     ORDER BY DATA_LENGTH + INDEX_LENGTH DESC LIMIT 200;
END $$

-- Turns on the statement and wait consumers the agent reads (they reset
-- when the server restarts unless set in my.cnf).
CREATE PROCEDURE IF NOT EXISTS artemis.enable_events_statements_consumers()
    SQL SECURITY DEFINER
BEGIN
    UPDATE performance_schema.setup_consumers SET enabled = 'YES'
     WHERE name IN ('events_statements_current', 'events_statements_history', 'events_statements_history_long', 'events_waits_current');
END $$
DELIMITER ;
GRANT EXECUTE ON PROCEDURE artemis.table_sizes TO 'artemis_monitor'@'%';
GRANT EXECUTE ON PROCEDURE artemis.enable_events_statements_consumers TO 'artemis_monitor'@'%';

-- 3. In EVERY schema to monitor (replace <schema>): the plan of one statement
--    as JSON, as Datadog's <schema>.explain_statement. It lives in the
--    application's schema so the statement's table names resolve there, and
--    runs as its definer (who can read those tables). Only one SELECT/WITH
--    statement is accepted: PREPARE runs one statement, and ';' is refused
--    besides.
DELIMITER $$
CREATE PROCEDURE IF NOT EXISTS <schema>.explain_statement(IN query TEXT)
    SQL SECURITY DEFINER
BEGIN
    DECLARE q TEXT DEFAULT TRIM(TRAILING ';' FROM TRIM(query));
    IF q NOT REGEXP '^[[:space:]]*(select|with)[[:space:]]' OR LOCATE(';', q) > 0 THEN
        SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'explain_statement: only one SELECT or WITH statement';
    END IF;
    SET @artemis_explain := CONCAT('EXPLAIN FORMAT=JSON ', q);
    PREPARE artemis_stmt FROM @artemis_explain;
    EXECUTE artemis_stmt;
    DEALLOCATE PREPARE artemis_stmt;
END $$
DELIMITER ;
GRANT EXECUTE ON PROCEDURE <schema>.explain_statement TO 'artemis_monitor'@'%';
