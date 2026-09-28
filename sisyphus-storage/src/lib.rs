//! 关系数据、日志和对象字节存储的实现。
//!
//! Server 负责配置合并、授权和编排；本 crate 持有持久化实现与迁移。

pub mod agents;
pub mod artifacts;
pub mod bundle;
pub mod database;
pub mod execution;
pub mod logs;
pub mod maintenance;
pub mod object_store;
pub mod postgres;
pub mod projects;
pub mod security;
#[path = "sqlite/smtp_config.rs"]
pub mod smtp_config;
#[path = "sqlite/snapshot.rs"]
pub mod snapshot;
pub mod sqlite;

// The backend contract suite lives beside the adapters so SQLite and PostgreSQL
// can execute the same observable setup/transaction assertions without exposing
// driver types to production callers.
#[cfg(test)]
mod backend_contract;

pub use object_store::S3Config;

#[cfg(test)]
mod test_support {
    use std::path::Path;

    pub const PASSWORD_HASH: &str = "opaque-password-hash";

    pub fn opaque_ciphertext(value: &str) -> Vec<u8> {
        format!("opaque-ciphertext-{value}").into_bytes()
    }

    pub fn sqlite_migrations() -> &'static sqlx::migrate::Migrator {
        static MIGRATIONS: sqlx::migrate::Migrator =
            sqlx::migrate!("../sisyphus-persistence/src/sqlite/migrations");
        &MIGRATIONS
    }

    pub fn postgres_migrations() -> &'static sqlx::migrate::Migrator {
        static MIGRATIONS: sqlx::migrate::Migrator =
            sqlx::migrate!("../sisyphus-persistence/src/postgres/migrations");
        &MIGRATIONS
    }

    pub fn prepare_layout(root: &Path) -> std::io::Result<()> {
        for sub in ["artifacts", "upgrade-packages", "backups"] {
            std::fs::create_dir_all(root.join(sub))?;
        }
        Ok(())
    }
}
