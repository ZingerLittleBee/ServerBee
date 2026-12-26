use crate::migration::Migrator;
use sea_orm::{ConnectOptions, ConnectionTrait, Database, DatabaseConnection};
use sea_orm_migration::MigratorTrait;
use tempfile::TempDir;
use tokio::sync::OnceCell;

static MIGRATED_TEMPLATE_DB: OnceCell<Vec<u8>> = OnceCell::const_new();

async fn migrated_template_bytes() -> &'static [u8] {
    MIGRATED_TEMPLATE_DB
        .get_or_init(|| async {
            let tmp = TempDir::new().unwrap();
            let db_path = tmp.path().join("template.db");
            let url = format!("sqlite:{}?mode=rwc", db_path.display());
            let mut opt = ConnectOptions::new(url);
            opt.max_connections(1);
            opt.sqlx_logging(false);
            let db = Database::connect(opt).await.unwrap();
            db.execute_unprepared("PRAGMA synchronous = OFF")
                .await
                .unwrap();
            db.execute_unprepared("PRAGMA journal_mode = DELETE")
                .await
                .unwrap();
            Migrator::up(&db, None).await.unwrap();
            db.close().await.unwrap();
            std::fs::read(&db_path).unwrap()
        })
        .await
        .as_slice()
}

pub async fn setup_test_db() -> (DatabaseConnection, TempDir) {
    let bytes = migrated_template_bytes().await;
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("test.db");
    std::fs::write(&db_path, bytes).unwrap();
    let url = format!("sqlite:{}?mode=rwc", db_path.display());
    let mut opt = ConnectOptions::new(url);
    opt.sqlx_logging(false);
    let db = Database::connect(opt).await.unwrap();
    db.execute_unprepared("PRAGMA synchronous = OFF")
        .await
        .unwrap();
    (db, tmp)
}
