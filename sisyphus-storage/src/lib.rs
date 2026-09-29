//! Database connections and generic local/S3 object infrastructure.
//!
//! Server 负责配置合并、授权和编排；业务迁移及产物持久化归 persistence。

pub mod agents;
pub mod database;
pub mod execution;
pub mod object_store;
pub mod postgres;
pub mod projects;
pub mod security;
#[path = "sqlite/smtp_config.rs"]
pub mod smtp_config;
#[path = "sqlite/snapshot.rs"]
pub mod snapshot;
pub mod sqlite;

pub use object_store::S3Config;

#[cfg(test)]
mod test_support {
    use std::path::Path;

    pub fn opaque_ciphertext(value: &str) -> Vec<u8> {
        format!("opaque-ciphertext-{value}").into_bytes()
    }

    pub fn sqlite_migrations() -> &'static sqlx::migrate::Migrator {
        static MIGRATIONS: sqlx::migrate::Migrator =
            sqlx::migrate!("../sisyphus-persistence/src/sqlite/migrations");
        &MIGRATIONS
    }

    pub fn prepare_layout(root: &Path) -> std::io::Result<()> {
        for sub in ["artifacts", "upgrade-packages", "backups"] {
            std::fs::create_dir_all(root.join(sub))?;
        }
        Ok(())
    }
}
