//! Generic SQLite migration/backup contract, independent of business schema.
#[path = "../../tests/support/tempdir.rs"]
mod test_tempdir;

use std::{borrow::Cow, path::Path};

use sisyphus_storage::database::{BACKUPS_DIR, DB_FILE_NAME, SqliteDatabase};
use sqlx::{
    migrate::Migrator,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};

static MIGRATIONS: Migrator = sqlx::migrate!("./tests/fixtures/infrastructure");

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn injected_upgrade_preserves_rows_and_backs_up_only_pending_migrations() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/.test-temp");
    std::fs::create_dir_all(&root).unwrap();
    let dir = test_tempdir::tempdir_in(root).unwrap();
    let prior = Migrator {
        migrations: Cow::Owned(vec![MIGRATIONS.migrations[0].clone()]),
        ignore_missing: false,
        locking: true,
        no_tx: false,
        table_name: MIGRATIONS.table_name.clone(),
        create_schemas: MIGRATIONS.create_schemas.clone(),
    };
    let database = SqliteDatabase::open(dir.path(), &prior).await.unwrap();
    sqlx::query("INSERT INTO infrastructure_probe (id) VALUES (42)")
        .execute(database.pool())
        .await
        .unwrap();
    let journal: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(database.pool())
        .await
        .unwrap();
    let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(database.pool())
        .await
        .unwrap();
    let timeout: i64 = sqlx::query_scalar("PRAGMA busy_timeout")
        .fetch_one(database.pool())
        .await
        .unwrap();
    assert_eq!(journal, "wal");
    assert_eq!(foreign_keys, 1);
    assert_eq!(timeout, 5000);
    database.pool().close().await;

    let upgraded = SqliteDatabase::open(dir.path(), &MIGRATIONS).await.unwrap();
    let row: (i64, Option<String>) = sqlx::query_as("SELECT id, label FROM infrastructure_probe")
        .fetch_one(upgraded.pool())
        .await
        .unwrap();
    assert_eq!(row, (42, None));
    upgraded.pool().close().await;
    let backups: Vec<_> = std::fs::read_dir(dir.path().join(BACKUPS_DIR))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(backups.len(), 1);
    let backup = SqlitePoolOptions::new()
        .connect_with(
            SqliteConnectOptions::new()
                .filename(backups[0].join(DB_FILE_NAME))
                .read_only(true),
        )
        .await
        .unwrap();
    let id: i64 = sqlx::query_scalar("SELECT id FROM infrastructure_probe")
        .fetch_one(&backup)
        .await
        .unwrap();
    assert_eq!(id, 42);
    assert!(
        sqlx::query("SELECT label FROM infrastructure_probe")
            .fetch_one(&backup)
            .await
            .is_err(),
        "backup must precede the upgrade"
    );
    backup.close().await;
    let reopened = SqliteDatabase::open(dir.path(), &MIGRATIONS).await.unwrap();
    assert_eq!(
        std::fs::read_dir(dir.path().join(BACKUPS_DIR))
            .unwrap()
            .count(),
        1
    );
    reopened.pool().close().await;
}
