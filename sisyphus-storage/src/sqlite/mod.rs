//! SQLite 适配器：池、PRAGMA 基线与注入迁移集合（迁移前自动备份）。
//!
//! 适配器入口 [`bootstrap_with_migrations`]：开池 → 校验待应用迁移 →
//! `VACUUM INTO` 一致性备份 → 前向迁移（ADR-0010）。

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use sqlx::{
    SqlitePool,
    migrate::Migrator,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};

/// SQLite 数据库文件名。
pub const DB_FILE_NAME: &str = "sisyphus.db";
/// 迁移前备份目录名。
pub const BACKUPS_DIR: &str = "backups";

/// Database, migration and backup errors.
#[derive(Debug)]
pub enum StoreError {
    /// Driver error.
    Db(sqlx::Error),
    /// Caller-supplied migration failed.
    Migrate(sqlx::migrate::MigrateError),
    /// Backup or filesystem error.
    Io(std::io::Error),
}
impl From<sqlx::Error> for StoreError {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e)
    }
}
impl From<sqlx::migrate::MigrateError> for StoreError {
    fn from(e: sqlx::migrate::MigrateError) -> Self {
        Self::Migrate(e)
    }
}
impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Db(e) => write!(f, "数据库错误：{e}"),
            Self::Migrate(e) => write!(f, "迁移错误：{e}"),
            Self::Io(e) => write!(f, "存储 IO 错误：{e}"),
        }
    }
}
impl std::error::Error for StoreError {}

/// 打开数据目录里的数据库：建池并应用 PRAGMA 基线
/// （WAL / NORMAL / busy_timeout 5000 / 外键，每连接生效，ADR-0004）。
async fn open_pool(db_path: &Path) -> Result<SqlitePool, StoreError> {
    let options = SqliteConnectOptions::new()
        .filename(db_path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(Duration::from_millis(5000))
        .foreign_keys(true);
    SqlitePoolOptions::new()
        .connect_with(options)
        .await
        .map_err(StoreError::from)
}

/// SQLite 适配器入口：开池 → 有待应用迁移则先备份 db 文件 → 前向迁移。
pub async fn bootstrap_with_migrations(
    data_dir: &Path,
    migrations: &Migrator,
) -> Result<SqlitePool, StoreError> {
    let db_path = data_dir.join(DB_FILE_NAME);
    let db_existed = db_path.is_file();
    let pool = open_pool(&db_path).await?;

    // 迁移前自动备份（ADR-0010）：只在确有待应用迁移时做，避免每次重启膨胀。
    if db_existed && has_pending_migrations(&pool, migrations).await? {
        let dest = backup_db(&pool, data_dir).await?;
        tracing::info!(backup = %dest.display(), "迁移前已备份数据库");
    }

    migrations.run(&pool).await?;
    Ok(pool)
}

/// 库中已应用版本是否落后于嵌入迁移（`_sqlx_migrations` 不存在视为全新）。
async fn has_pending_migrations(
    pool: &SqlitePool,
    migrations: &Migrator,
) -> Result<bool, StoreError> {
    let marker: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
    )
    .fetch_optional(pool)
    .await?;
    let applied: Vec<i64> = if marker.is_some() {
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations")
            .fetch_all(pool)
            .await?
    } else {
        Vec::new()
    };
    Ok(migrations
        .migrations
        .iter()
        .any(|m| !applied.contains(&m.version)))
}

/// 迁移前备份：`VACUUM INTO` 在线一致性快照（ADR-0004「或走 backup API」路线），
/// 单文件落 `backups/<毫秒时间戳>/`，免去拷贝运行中的 `-wal`/`-shm`。
async fn backup_db(pool: &SqlitePool, data_dir: &Path) -> Result<PathBuf, StoreError> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| StoreError::Io(std::io::Error::other(e)))?
        .as_millis();
    let dest = data_dir
        .join(BACKUPS_DIR)
        .join(stamp.to_string())
        .join(DB_FILE_NAME);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let dest_str = dest.to_string_lossy().into_owned();
    sqlx::query("VACUUM INTO ?")
        .bind(&dest_str)
        .execute(pool)
        .await?;
    Ok(dest)
}

/// 当前 Unix 毫秒时间戳（落库时间列统一用毫秒，与 Revision 语义一致）。
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("系统时钟晚于 Unix 纪元")
        .as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn caller_supplies_migrations_and_transactions_roll_back() {
        static MIGRATIONS: Migrator = sqlx::migrate!("./tests/fixtures/infrastructure");
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
        let dir = crate::test_tempdir::tempdir_in(root).expect("data directory");
        let database = crate::database::SqliteDatabase::open(dir.path(), &MIGRATIONS)
            .await
            .expect("injected migration");
        let mut tx = database.begin().await.expect("transaction");
        sqlx::query("INSERT INTO infrastructure_probe (id) VALUES (1)")
            .execute(&mut *tx)
            .await
            .expect("insert");
        tx.rollback().await.expect("rollback");
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM infrastructure_probe")
            .fetch_one(database.pool())
            .await
            .expect("count");
        assert_eq!(count, 0);
    }
}
