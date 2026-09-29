//! SQLite project secret repository; ciphertext is opaque.

use super::StoreError;
pub use sisyphus_storage::projects::secrets::SecretRow;
use sqlx::{Row, SqlitePool};

/// SQLite project secret repository; ciphertext is opaque.
#[derive(Debug, Clone)]
pub struct SecretRepo {
    pool: SqlitePool,
}

impl SecretRepo {
    /// 以连接池构造。
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 建或覆写机密：`(project_id, name)` 命中即覆写（密文与操作人更新、
    /// 创建时间保留），未命中即新建。时间与操作人由调用侧传入（与 API 层
    /// 的 now 同一取值）。
    pub async fn upsert(
        &self,
        project_id: i64,
        name: &str,
        ciphertext: &[u8],
        updated_by: &str,
        now: i64,
    ) -> Result<SecretRow, StoreError> {
        let row = sqlx::query_as::<_, (i64, i64, String, Vec<u8>, String, i64, i64)>(
            "INSERT INTO secrets (project_id, name, ciphertext, updated_by, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(project_id, name) DO UPDATE SET
                 ciphertext = excluded.ciphertext,
                 updated_by = excluded.updated_by,
                 updated_at = excluded.updated_at
             RETURNING id, project_id, name, ciphertext, updated_by, created_at, updated_at",
        )
        .bind(project_id)
        .bind(name)
        .bind(ciphertext)
        .bind(updated_by)
        .bind(now)
        .bind(now)
        .fetch_one(&self.pool)
        .await?;
        Ok(SecretRow {
            id: row.0,
            project_id: row.1,
            name: row.2,
            ciphertext: row.3,
            updated_by: row.4,
            created_at: row.5,
            updated_at: row.6,
        })
    }

    /// 项目机密名清单（按名排序输出稳定；只含名，值永不出库面）。
    pub async fn list_names(&self, project_id: i64) -> Result<Vec<String>, StoreError> {
        let names =
            sqlx::query_scalar("SELECT name FROM secrets WHERE project_id = ? ORDER BY name")
                .bind(project_id)
                .fetch_all(&self.pool)
                .await?;
        Ok(names)
    }

    /// 机密名是否存在（票 B2b-T7：建/覆写前区分审计事件类型——同名已存
    /// 即覆写）。只查存在性，不读值（值只写不读纪律不破）。
    pub async fn exists(&self, project_id: i64, name: &str) -> Result<bool, StoreError> {
        let hit: Option<i64> =
            sqlx::query_scalar("SELECT 1 FROM secrets WHERE project_id = ? AND name = ? LIMIT 1")
                .bind(project_id)
                .bind(name)
                .fetch_optional(&self.pool)
                .await?;
        Ok(hit.is_some())
    }

    /// 按名批量取密文（engine 下发路径专用读，ADR-0015：解密仅用于「未来
    /// 下发批次（engine/Agent）」——这是该批次的前置实现，REST 面仍无读值
    /// 端点，值只写不读纪律不破）。返回命中的 (名 → 密文)；不存在的名不在
    /// 结果里，由 engine 记缺失并走 fail-fast（票 #46 AC）。
    pub async fn ciphertexts(
        &self,
        project_id: i64,
        names: &[&str],
    ) -> Result<std::collections::HashMap<String, Vec<u8>>, StoreError> {
        let mut out = std::collections::HashMap::new();
        if names.is_empty() {
            return Ok(out);
        }
        let placeholders = std::iter::repeat_n("?", names.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT name, ciphertext FROM secrets WHERE project_id = ? AND name IN ({placeholders})"
        );
        // 动态 SQL 面经人工审计：动态成分只有按 names.len() 生成的 `?`
        // 占位符，全部值经 bind 参数注入——无用户可控文本进 SQL 文本，
        // 包 AssertSqlSafe 即 sqlx 0.9 的审计标记通道（与 raw_sql 纪律一致）。
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id);
        for name in names {
            q = q.bind(name);
        }
        let rows = q.fetch_all(&self.pool).await?;
        for row in rows {
            let name: String = row.try_get("name")?;
            let ciphertext: Vec<u8> = row.try_get("ciphertext")?;
            out.insert(name, ciphertext);
        }
        Ok(out)
    }

    /// 删除机密（名消失，AC：DELETE 后名不在清单）。以项目 + 名双条件
    /// 命中才删；不存在返回 `false`（调用侧 404，不暴露存在性）。
    pub async fn delete(&self, project_id: i64, name: &str) -> Result<bool, StoreError> {
        let result = sqlx::query("DELETE FROM secrets WHERE project_id = ? AND name = ?")
            .bind(project_id)
            .bind(name)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }
}
