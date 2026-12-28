use sea_orm_migration::SchemaManagerConnection;
use sea_orm_migration::prelude::*;
use sqlx::{Connection, Executor, Row};

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20260525_000034_agent_registration_redesign"
    }
}

const REBUILD_SERVERS_SQL: &str = r#"
DROP INDEX IF EXISTS idx_servers_fingerprint;
CREATE TABLE servers_new (
    id TEXT PRIMARY KEY NOT NULL,
    token_hash TEXT,
    token_prefix TEXT,
    name TEXT NOT NULL,
    cpu_name TEXT,
    cpu_cores INTEGER,
    cpu_arch TEXT,
    os TEXT,
    kernel_version TEXT,
    mem_total INTEGER,
    swap_total INTEGER,
    disk_total INTEGER,
    ipv4 TEXT,
    ipv6 TEXT,
    region TEXT,
    country_code TEXT,
    virtualization TEXT,
    agent_version TEXT,
    group_id TEXT,
    weight INTEGER NOT NULL DEFAULT 0,
    hidden INTEGER NOT NULL DEFAULT 0,
    remark TEXT,
    public_remark TEXT,
    price REAL,
    billing_cycle TEXT,
    currency TEXT,
    expired_at TIMESTAMP,
    traffic_limit INTEGER,
    traffic_limit_type TEXT,
    billing_start_day INTEGER,
    capabilities INTEGER NOT NULL,
    protocol_version INTEGER NOT NULL,
    features TEXT NOT NULL DEFAULT '[]',
    last_remote_addr TEXT,
    fingerprint TEXT,
    created_at TIMESTAMP NOT NULL,
    updated_at TIMESTAMP NOT NULL,
    FOREIGN KEY (group_id) REFERENCES server_groups(id) ON DELETE SET NULL
);
INSERT INTO servers_new (
    id, token_hash, token_prefix, name,
    cpu_name, cpu_cores, cpu_arch, os, kernel_version,
    mem_total, swap_total, disk_total,
    ipv4, ipv6, region, country_code, virtualization, agent_version,
    group_id, weight, hidden, remark, public_remark,
    price, billing_cycle, currency, expired_at,
    traffic_limit, traffic_limit_type,
    created_at, updated_at,
    capabilities, protocol_version, billing_start_day,
    features, last_remote_addr, fingerprint
)
SELECT
    id, token_hash, token_prefix, name,
    cpu_name, cpu_cores, cpu_arch, os, kernel_version,
    mem_total, swap_total, disk_total,
    ipv4, ipv6, region, country_code, virtualization, agent_version,
    group_id, weight, hidden, remark, public_remark,
    price, billing_cycle, currency, expired_at,
    traffic_limit, traffic_limit_type,
    created_at, updated_at,
    capabilities, protocol_version, billing_start_day,
    features, last_remote_addr, fingerprint
FROM servers;
DROP TABLE servers;
ALTER TABLE servers_new RENAME TO servers;
CREATE INDEX idx_servers_group_id ON servers(group_id);
CREATE TRIGGER IF NOT EXISTS check_billing_start_day
BEFORE INSERT ON servers
FOR EACH ROW
WHEN NEW.billing_start_day IS NOT NULL AND (NEW.billing_start_day < 1 OR NEW.billing_start_day > 28)
BEGIN
    SELECT RAISE(ABORT, 'billing_start_day must be between 1 and 28');
END;
CREATE TRIGGER IF NOT EXISTS check_billing_start_day_update
BEFORE UPDATE ON servers
FOR EACH ROW
WHEN NEW.billing_start_day IS NOT NULL AND (NEW.billing_start_day < 1 OR NEW.billing_start_day > 28)
BEGIN
    SELECT RAISE(ABORT, 'billing_start_day must be between 1 and 28');
END;
"#;

fn sqlite_err(err: sqlx::Error) -> DbErr {
    DbErr::Migration(err.to_string())
}

async fn rebuild_servers_table(pool: &sqlx::SqlitePool) -> Result<(), DbErr> {
    let mut conn = pool.acquire().await.map_err(sqlite_err)?;
    let fk_row = (&mut *conn)
        .fetch_one("PRAGMA foreign_keys")
        .await
        .map_err(sqlite_err)?;
    let fk_was_on: i64 = fk_row.try_get(0).map_err(sqlite_err)?;

    if fk_was_on != 0 {
        (&mut *conn)
            .execute("PRAGMA foreign_keys = OFF")
            .await
            .map_err(sqlite_err)?;
    }

    let tx_res: Result<(), DbErr> = match conn.begin().await {
        Ok(mut tx) => match (&mut *tx).execute(REBUILD_SERVERS_SQL).await {
            Ok(_) => tx.commit().await.map_err(sqlite_err),
            Err(err) => {
                let _ = tx.rollback().await;
                Err(sqlite_err(err))
            }
        },
        Err(err) => Err(sqlite_err(err)),
    };

    if fk_was_on != 0 {
        let restore_res = (&mut *conn)
            .execute("PRAGMA foreign_keys = ON")
            .await
            .map_err(sqlite_err);
        if tx_res.is_ok() {
            restore_res?;
        }
    }

    tx_res
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();

        // 1 & 2. Drop the fingerprint unique index and rebuild `servers` so token
        //    columns become nullable while preserving `group_id` FK and
        //    `billing_start_day` triggers.
        //
        //    SQLite requires `PRAGMA foreign_keys = OFF` OUTSIDE a transaction on
        //    the exact same connection that executes `DROP TABLE servers`;
        //    otherwise `DROP TABLE servers` fires `ON DELETE CASCADE` on all
        //    child tables referencing `servers(id)`. Pin a single pooled SQLite
        //    connection so toggling the pragma and running the rebuild transaction
        //    cannot hop across connections, and always restore the pragma.
        let pool = match db {
            SchemaManagerConnection::Connection(conn) => conn.get_sqlite_connection_pool(),
            SchemaManagerConnection::Transaction(_) => {
                return Err(DbErr::Migration(
                    "m20260525_000034_agent_registration_redesign requires a non-transactional SQLite connection to toggle PRAGMA foreign_keys".to_string(),
                ));
            }
        };

        rebuild_servers_table(pool).await?;

        // 3. Wipe legacy enrollment + recovery_job tables; rebuild enrollments.
        db.execute_unprepared("DROP TABLE IF EXISTS agent_enrollments")
            .await?;
        db.execute_unprepared("DROP TABLE IF EXISTS recovery_job")
            .await?;

        db.execute_unprepared(
            r#"
            CREATE TABLE agent_enrollments (
                id TEXT PRIMARY KEY NOT NULL,
                code_hash TEXT NOT NULL,
                code_prefix TEXT NOT NULL,
                target_server_id TEXT NOT NULL
                    REFERENCES servers(id) ON DELETE CASCADE,
                created_by TEXT NOT NULL REFERENCES users(id),
                expires_at TIMESTAMP NOT NULL,
                consumed_at TIMESTAMP,
                revoked_at TIMESTAMP,
                created_at TIMESTAMP NOT NULL
            );
            CREATE UNIQUE INDEX idx_enrollments_active_per_server
                ON agent_enrollments(target_server_id)
                WHERE consumed_at IS NULL AND revoked_at IS NULL;
            CREATE INDEX idx_enrollments_code_prefix
                ON agent_enrollments(code_prefix);
            "#,
        )
        .await?;

        Ok(())
    }

    async fn down(&self, _: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, DatabaseBackend, SqlxSqliteConnector, Statement};
    use sea_orm_migration::MigratorTrait;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    use crate::migration::Migrator;

    async fn count_rows(db: &sea_orm::DatabaseConnection, table: &str) -> i64 {
        db.query_one(Statement::from_string(
            DatabaseBackend::Sqlite,
            format!("SELECT COUNT(*) AS cnt FROM {table}"),
        ))
        .await
        .expect("count query")
        .expect("count row")
        .try_get("", "cnt")
        .expect("cnt column")
    }

    #[tokio::test]
    async fn servers_rebuild_preserves_child_rows_group_fk_and_billing_triggers_with_fk_on() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("upgrade.db");
        let connect_options = SqliteConnectOptions::new()
            .filename(&db_path)
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(connect_options)
            .await
            .expect("connect sqlite pool with foreign_keys=ON");
        let db = SqlxSqliteConnector::from_sqlx_sqlite_pool(pool);

        let before_redesign = Migrator::migrations()
            .iter()
            .position(|m| m.name() == "m20260525_000034_agent_registration_redesign")
            .expect("redesign migration must exist");
        Migrator::up(&db, Some(before_redesign as u32))
            .await
            .expect("run migrations before 000034");

        // Seed parent group, server, and child rows across CASCADE tables created
        // in prior migrations (000001, 000004, 000005, 000029, 000032).
        db.execute_unprepared(
            r#"
            INSERT INTO server_groups (id, name, weight, created_at)
                VALUES ('grp-1', 'Production', 0, CURRENT_TIMESTAMP);
            INSERT INTO servers (
                id, token_hash, token_prefix, name, group_id, weight, hidden,
                capabilities, protocol_version, billing_start_day, features,
                created_at, updated_at
            ) VALUES (
                'srv-1', 'hash-1', 'pref-1', 'Web 1', 'grp-1', 0, 0,
                1852, 1, 15, '[]',
                CURRENT_TIMESTAMP, CURRENT_TIMESTAMP
            );
            INSERT INTO server_tags (server_id, tag) VALUES ('srv-1', 'prod');
            INSERT INTO network_probe_target (id, name, provider, location, target, probe_type, created_at, updated_at)
                VALUES ('npt-1', 'CF', 'Cloudflare', 'Global', '1.1.1.1', 'icmp', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP);
            INSERT INTO network_probe_config (id, server_id, target_id, created_at)
                VALUES ('npc-1', 'srv-1', 'npt-1', CURRENT_TIMESTAMP);
            INSERT INTO network_probe_record (server_id, target_id, avg_latency, min_latency, max_latency, packet_loss, packet_sent, packet_received, timestamp)
                VALUES ('srv-1', 'npt-1', 10.0, 9.0, 11.0, 0.0, 4, 4, CURRENT_TIMESTAMP);
            INSERT INTO traffic_hourly (server_id, hour, bytes_in, bytes_out)
                VALUES ('srv-1', CURRENT_TIMESTAMP, 100, 200);
            INSERT INTO traffic_daily (server_id, date, bytes_in, bytes_out)
                VALUES ('srv-1', '2026-05-24', 1000, 2000);
            INSERT INTO ip_quality_snapshot (id, server_id, ip, checked_at)
                VALUES ('iqs-1', 'srv-1', '1.2.3.4', CURRENT_TIMESTAMP);
            INSERT INTO traceroute_record (id, server_id, target, protocol, started_at, total_rounds, completed_rounds, hops_json)
                VALUES ('tr-1', 'srv-1', '1.1.1.1', 'icmp', 1700000000, 1, 1, '[]');
            "#,
        )
        .await
        .expect("seed pre-000034 rows");

        // Apply migration 000034.
        Migrator::up(&db, Some(1))
            .await
            .expect("apply migration 000034");

        // 1. RSC-BUG-001: Every child table row must survive the servers rebuild.
        for table in [
            "server_tags",
            "network_probe_config",
            "network_probe_record",
            "traffic_hourly",
            "traffic_daily",
            "ip_quality_snapshot",
            "traceroute_record",
        ] {
            assert_eq!(
                count_rows(&db, table).await,
                1,
                "migration 000034 must not CASCADE-delete rows from {table}"
            );
        }

        // PRAGMA foreign_keys must be restored to ON.
        let fk_enabled: i64 = db
            .query_one(Statement::from_string(
                DatabaseBackend::Sqlite,
                "PRAGMA foreign_keys".to_string(),
            ))
            .await
            .expect("query pragma")
            .expect("pragma row")
            .try_get("", "foreign_keys")
            .expect("foreign_keys value");
        assert_eq!(
            fk_enabled, 1,
            "PRAGMA foreign_keys must remain ON after 000034"
        );

        // 2. RSC-BUG-002 (FK): Deleting server_groups row must SET NULL on servers.group_id.
        db.execute_unprepared("DELETE FROM server_groups WHERE id = 'grp-1'")
            .await
            .expect("delete server group");
        let group_id: Option<String> = db
            .query_one(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT group_id FROM servers WHERE id = 'srv-1'".to_string(),
            ))
            .await
            .expect("select group_id")
            .expect("server row")
            .try_get("", "group_id")
            .expect("group_id column");
        assert!(
            group_id.is_none(),
            "deleting a server group must clear servers.group_id via ON DELETE SET NULL"
        );

        // 3. RSC-BUG-002 (triggers): billing_start_day triggers must reject out-of-range values
        //    on both INSERT and UPDATE.
        let bad_insert = db
            .execute_unprepared(
                "INSERT INTO servers (id, name, weight, hidden, capabilities, protocol_version, billing_start_day, features, created_at, updated_at)
                 VALUES ('srv-bad', 'Bad', 0, 0, 0, 1, 29, '[]', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            )
            .await;
        assert!(
            bad_insert.is_err(),
            "check_billing_start_day trigger must reject billing_start_day = 29 on INSERT"
        );

        let bad_update = db
            .execute_unprepared("UPDATE servers SET billing_start_day = 0 WHERE id = 'srv-1'")
            .await;
        assert!(
            bad_update.is_err(),
            "check_billing_start_day_update trigger must reject billing_start_day = 0 on UPDATE"
        );

        // Valid billing_start_day update must still succeed.
        db.execute_unprepared("UPDATE servers SET billing_start_day = 28 WHERE id = 'srv-1'")
            .await
            .expect("valid billing_start_day update");

        // 4. Child ON DELETE CASCADE must still work after rebuild.
        db.execute_unprepared("DELETE FROM servers WHERE id = 'srv-1'")
            .await
            .expect("delete server");
        assert_eq!(
            count_rows(&db, "server_tags").await,
            0,
            "child ON DELETE CASCADE must still function after rebuild"
        );
        assert_eq!(
            count_rows(&db, "traceroute_record").await,
            0,
            "traceroute_record ON DELETE CASCADE must still function after rebuild"
        );

        // 5. All subsequent migrations through head must apply cleanly.
        Migrator::up(&db, None)
            .await
            .expect("run remaining migrations cleanly");
    }
}
