//! 个人访问令牌 repo（票 B2b-T3，ADR-0014）。
//!
//! PAT 落库面：Server 提供 token 哈希，库里只存唯一哈希，
//! 明文只在创建响应出现一次。吊销 = 删行（下一请求即 401）；
//! `expires_at` 可空（NULL = 永不过期）。Agent token（`sisa_`）复用同一
//! 基座，落表与签发/吊销管理面随 Agent 批次。
//!
//! 时间参数显式传入（不取系统时钟），过期语义可直测（与 sessions 同形：
//! `expires_at <= now` 一律 `None`）。

use sqlx::SqlitePool;

use super::StoreError;
use super::is_unique_violation;

pub use sisyphus_storage::security::tokens::PatRow;

/// PAT repo：创建 / 列表 / 吊销（删行）/ 按哈希查有效行。
#[derive(Debug, Clone)]
pub struct PatRepo {
    pool: SqlitePool,
}

impl PatRepo {
    /// 以连接池构造。
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 写入 PAT 行；token 哈希撞唯一约束（32 字节随机碰撞，概率上不可达）
    /// 返回 [`StoreError::Unique`]，调用侧换 token 重试。
    pub async fn insert(
        &self,
        user_id: i64,
        name: &str,
        token_hash: &str,
        expires_at: Option<i64>,
        created_at: i64,
    ) -> Result<PatRow, StoreError> {
        let result = sqlx::query(
            "INSERT INTO personal_access_tokens (user_id, name, token_hash, expires_at, created_at)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(user_id)
        .bind(name)
        .bind(token_hash)
        .bind(expires_at)
        .bind(created_at)
        .execute(&self.pool)
        .await;
        let result = match result {
            Ok(result) => result,
            Err(e) if is_unique_violation(&e) => {
                return Err(StoreError::Unique(
                    "token 哈希撞唯一约束（随机碰撞，概率上不可达）".into(),
                ));
            }
            Err(e) => return Err(e.into()),
        };
        Ok(PatRow {
            id: result.last_insert_rowid(),
            user_id,
            name: name.to_string(),
            token_hash: token_hash.to_string(),
            expires_at,
            created_at,
        })
    }

    /// 列出用户全部 PAT（按创建时间升序；值形态由 API 层裁剪，只有
    /// 名/时间/过期）。
    pub async fn list_by_user(&self, user_id: i64) -> Result<Vec<PatRow>, StoreError> {
        let rows = sqlx::query_as::<_, (i64, i64, String, String, Option<i64>, i64)>(
            "SELECT id, user_id, name, token_hash, expires_at, created_at
             FROM personal_access_tokens WHERE user_id = ? ORDER BY created_at, id",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(pat_from_row).collect())
    }

    /// 吊销（删行，下一请求即 401）。以 id + 属主双条件命中才删——他人
    /// 的 PAT id 不可吊销（返回 `false`，调用侧 404，不暴露存在性）。
    pub async fn delete(&self, user_id: i64, id: i64) -> Result<bool, StoreError> {
        let result = sqlx::query("DELETE FROM personal_access_tokens WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 按 id + 属主取一行（票 B2b-T7：吊销前取令牌名落审计 detail）。
    /// 他人 id 一律 `None`（与吊销的「不暴露存在性」同一纪律）。
    pub async fn get_by_user(&self, user_id: i64, id: i64) -> Result<Option<PatRow>, StoreError> {
        let row = sqlx::query_as::<_, (i64, i64, String, String, Option<i64>, i64)>(
            "SELECT id, user_id, name, token_hash, expires_at, created_at
             FROM personal_access_tokens WHERE id = ? AND user_id = ?",
        )
        .bind(id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(pat_from_row))
    }

    /// 认证路径：按哈希取有效行（过期与吊销同表为 `None`——与「行存在
    /// 与否」不可区分，一律 401）。
    pub async fn find_valid_by_hash(
        &self,
        token_hash: &str,
        now: i64,
    ) -> Result<Option<PatRow>, StoreError> {
        let row = sqlx::query_as::<_, (i64, i64, String, String, Option<i64>, i64)>(
            "SELECT id, user_id, name, token_hash, expires_at, created_at
             FROM personal_access_tokens
             WHERE token_hash = ? AND (expires_at IS NULL OR expires_at > ?)",
        )
        .bind(token_hash)
        .bind(now)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(pat_from_row))
    }
}

fn pat_from_row(row: (i64, i64, String, String, Option<i64>, i64)) -> PatRow {
    PatRow {
        id: row.0,
        user_id: row.1,
        name: row.2,
        token_hash: row.3,
        expires_at: row.4,
        created_at: row.5,
    }
}
