//! SQLite global SMTP settings persistence.

use sisyphus_storage::database::StoreError;
pub use sisyphus_storage::smtp_config::{SmtpConfigRow, SmtpTls};
use sqlx::SqlitePool;

/// SQLite global SMTP settings repository.
#[derive(Debug, Clone)]
pub struct SmtpConfigRepo {
    pool: SqlitePool,
}

impl SmtpConfigRepo {
    /// 以连接池构造。
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 取全局 SMTP 配置（单行 id=1）；未配置返回 `None`。`tls` 解析为 [`SmtpTls`]，
    /// 损坏值落 [`StoreError::Invalid`]（正常路径不触发）。
    pub async fn get(&self) -> Result<Option<SmtpConfigRow>, StoreError> {
        let row = sqlx::query_as::<_, (String, i64, Option<String>, Option<Vec<u8>>, String, String, String, i64)>(
            "SELECT host, port, username, password_ciphertext, tls, from_address, updated_by, updated_at
             FROM global_smtp_config WHERE id = 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(match row {
            Some(r) => {
                let tls = SmtpTls::parse(&r.4)
                    .ok_or_else(|| StoreError::Invalid(format!("smtp tls 值损坏：{}", r.4)))?;
                Some(SmtpConfigRow {
                    host: r.0,
                    port: r.1,
                    username: r.2,
                    password_ciphertext: r.3,
                    tls,
                    from_address: r.5,
                    updated_by: r.6,
                    updated_at: r.7,
                })
            }
            None => None,
        })
    }

    /// 建或覆写全局 SMTP 配置（单行 id=1 upsert）。`ciphertext` 由调用侧经
    /// Server 加密后传入（`None`=无密码/无认证）；`tls` 落
    /// [`SmtpTls::as_str`]。参数过 clippy too_many_arguments 阈（8 列写入，
    /// 同 grpc.rs:518 先例 allow）。
    #[allow(clippy::too_many_arguments)]
    pub async fn set(
        &self,
        host: &str,
        port: i64,
        username: Option<&str>,
        ciphertext: Option<&[u8]>,
        tls: SmtpTls,
        from_address: &str,
        updated_by: &str,
        now: i64,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO global_smtp_config
                 (id, host, port, username, password_ciphertext, tls, from_address, updated_by, updated_at)
             VALUES (1, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
                 host = excluded.host, port = excluded.port, username = excluded.username,
                 password_ciphertext = excluded.password_ciphertext, tls = excluded.tls,
                 from_address = excluded.from_address, updated_by = excluded.updated_by,
                 updated_at = excluded.updated_at",
        )
        .bind(host)
        .bind(port)
        .bind(username)
        .bind(ciphertext)
        .bind(tls.as_str())
        .bind(from_address)
        .bind(updated_by)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
