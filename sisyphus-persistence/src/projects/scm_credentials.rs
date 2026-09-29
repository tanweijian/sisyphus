//! SQLite project SCM credential repository; ciphertext is opaque.

use super::StoreError;
pub use sisyphus_storage::projects::scm_credentials::ScmCredentialRow;
use sqlx::SqlitePool;

/// SQLite project SCM credential repository; ciphertext is opaque.
#[derive(Debug, Clone)]
pub struct ScmCredentialRepo {
    pool: SqlitePool,
}

impl ScmCredentialRepo {
    /// 以连接池构造。
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 建或覆写 SCM 凭据（PUT 整份替换语义）。`username` 与 `ciphertext` 皆空
    /// = 删行（清凭据）；否则 upsert：两列一并落到新值，未给者置 NULL。
    /// `ciphertext` 由调用侧（Server）加密后传入。
    pub async fn set(
        &self,
        project_id: i64,
        username: Option<&str>,
        ciphertext: Option<&[u8]>,
        updated_by: &str,
        now: i64,
    ) -> Result<(), StoreError> {
        // 双皆空 = 清凭据（删行；不存在亦无妨）。
        if username.is_none() && ciphertext.is_none() {
            sqlx::query("DELETE FROM project_scm_credentials WHERE project_id = ?")
                .bind(project_id)
                .execute(&self.pool)
                .await?;
            return Ok(());
        }
        // upsert：主键 project_id 冲突即整份替换（username + 密文 + 操作人 + 时间）。
        sqlx::query(
            "INSERT INTO project_scm_credentials
                 (project_id, username, password_ciphertext, updated_by, updated_at)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(project_id) DO UPDATE SET
                 username = excluded.username,
                 password_ciphertext = excluded.password_ciphertext,
                 updated_by = excluded.updated_by,
                 updated_at = excluded.updated_at",
        )
        .bind(project_id)
        .bind(username)
        .bind(ciphertext)
        .bind(updated_by)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 取项目 SCM 凭据（探测路径用：username 明文 + 密文，调用侧解密密码）。
    /// 无行返回 `None`（未配置凭据）。值只写不读纪律不破：本读专为探测/下发
    /// 批次（ADR-0015「解密仅用于探测/Agent 下发」），REST 面无读值端点。
    pub async fn get(&self, project_id: i64) -> Result<Option<ScmCredentialRow>, StoreError> {
        let row = sqlx::query_as::<_, (i64, Option<String>, Option<Vec<u8>>, String, i64)>(
            "SELECT project_id, username, password_ciphertext, updated_by, updated_at
             FROM project_scm_credentials WHERE project_id = ?",
        )
        .bind(project_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| ScmCredentialRow {
            project_id: r.0,
            username: r.1,
            password_ciphertext: r.2,
            updated_by: r.3,
            updated_at: r.4,
        }))
    }
}
