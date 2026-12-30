use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261230_000089_hot_query_indexes"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();

        // Partial covering index for network probe anomaly queries.
        // Kept partial (anomalies are typically <1% of rows) so it stays tiny
        // and does not evict SQLite page cache like a full covering index would.
        db.execute_unprepared(
            "CREATE INDEX IF NOT EXISTS idx_npr_anomalies_partial \
             ON network_probe_record(server_id, timestamp, avg_latency, packet_loss) \
             WHERE packet_loss > 0.1 OR avg_latency > 100.0",
        )
        .await?;

        for ddl in [
            "CREATE INDEX IF NOT EXISTS idx_audit_logs_action_created ON audit_logs(action, created_at DESC)",
            "CREATE INDEX IF NOT EXISTS idx_audit_logs_user_created ON audit_logs(user_id, created_at DESC)",
            "CREATE INDEX IF NOT EXISTS idx_uptime_daily_date ON uptime_daily(date)",
            "CREATE INDEX IF NOT EXISTS idx_alert_states_resolved_updated ON alert_states(resolved, updated_at DESC)",
            "CREATE INDEX IF NOT EXISTS idx_alert_states_server_id ON alert_states(server_id)",
            "CREATE INDEX IF NOT EXISTS idx_docker_event_timestamp ON docker_event(timestamp)",
            "CREATE INDEX IF NOT EXISTS idx_traffic_daily_date ON traffic_daily(date)",
            "CREATE INDEX IF NOT EXISTS idx_ping_records_server_id ON ping_records(server_id)",
            "CREATE INDEX IF NOT EXISTS idx_ping_records_task_time ON ping_records(task_id, time)",
            "CREATE INDEX IF NOT EXISTS idx_task_results_server_id ON task_results(server_id)",
            "CREATE INDEX IF NOT EXISTS idx_network_probe_record_target_id ON network_probe_record(target_id)",
            "CREATE INDEX IF NOT EXISTS idx_block_list_origin_created_id ON block_list(origin, created_at DESC, id DESC)",
            "CREATE INDEX IF NOT EXISTS idx_security_event_severity_created_id ON security_event(severity, created_at DESC, id DESC)",
        ] {
            db.execute_unprepared(ddl).await?;
        }

        // Drop redundant non-unique (server_id, time) index duplicated by
        // unique `idx_records_hourly_server_time` from m20260327_000012.
        db.execute_unprepared("DROP INDEX IF EXISTS idx_records_hourly_server_id_time")
            .await?;

        // Refresh sqlite_stat1 for `audit_logs` so SQLite activates index
        // skip-scan for `SELECT DISTINCT action/user_id`. Scoped to
        // `audit_logs` rather than a full-DB ANALYZE because global stats on
        // `network_probe_record` cause SQLite to choose a full-table automatic
        // covering index on sparkline window joins instead of
        // `idx_network_probe_record_server_timestamp`.
        db.execute_unprepared("ANALYZE audit_logs").await?;

        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}
