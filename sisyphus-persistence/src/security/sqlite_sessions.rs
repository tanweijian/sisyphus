//! 会话 repo（票 B2b-T1，ADR-0014）。
//!
//! 主键是 Server 提供的 session id 哈希，原始 id
//! 只存在于 cookie——DB 泄露拿不到可用凭据。行在库里，Server 重启不掉线；
//! 滑动过期 = 认证路径 [`SessionRepo::touch`] 顺延；登出/禁用删行。
//! 时间参数显式传入（不取系统时钟），过期语义可直测。

use sqlx::SqlitePool;

use super::StoreError;
use super::is_unique_violation;

pub use sisyphus_storage::security::sessions::SessionRow;

/// 会话 repo：写入 / 有效读取 / 顺延 / 删除。
#[derive(Debug, Clone)]
pub struct SessionRepo {
    pool: SqlitePool,
}

impl SessionRepo {
    /// 以连接池构造。
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 写入会话行；id 哈希撞主键（32 字节随机碰撞，概率上不可达）返回
    /// [`StoreError::Unique`]，调用侧换 id 重试。`remember_me` 落库以跨请求
    /// 还原会话形态（中间件续发 cookie / 滑动 TTL 按本字段分岔，票 #114）。
    pub async fn insert(
        &self,
        id_hash: &str,
        user_id: i64,
        created_at: i64,
        expires_at: i64,
        remember_me: bool,
    ) -> Result<(), StoreError> {
        let result = sqlx::query(
            "INSERT INTO sessions (id_hash, user_id, created_at, expires_at, remember_me) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(id_hash)
        .bind(user_id)
        .bind(created_at)
        .bind(expires_at)
        .bind(remember_me)
        .execute(&self.pool)
        .await;
        match result {
            Ok(_) => Ok(()),
            Err(e) if is_unique_violation(&e) => Err(StoreError::Unique(
                "session id 哈希撞主键（随机碰撞，概率上不可达）".into(),
            )),
            Err(e) => Err(e.into()),
        }
    }

    /// 取未过期的会话行（`expires_at <= now` 一律 `None`：过期即认证失败，
    /// 与「行存在与否」不可区分）。
    pub async fn get_valid(
        &self,
        id_hash: &str,
        now: i64,
    ) -> Result<Option<SessionRow>, StoreError> {
        let row = sqlx::query_as::<_, (i64, i64, i64, i64)>(
            "SELECT user_id, created_at, expires_at, remember_me FROM sessions \
             WHERE id_hash = ? AND expires_at > ?",
        )
        .bind(id_hash)
        .bind(now)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(
            |(user_id, created_at, expires_at, remember_me)| SessionRow {
                user_id,
                created_at,
                expires_at,
                remember_me: remember_me != 0,
            },
        ))
    }

    /// 顺延过期时间（滑动过期的写侧；只在 `get_valid` 命中后调用）。
    pub async fn touch(&self, id_hash: &str, expires_at: i64) -> Result<(), StoreError> {
        sqlx::query("UPDATE sessions SET expires_at = ? WHERE id_hash = ?")
            .bind(expires_at)
            .bind(id_hash)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 删除会话行（登出即刻失效 / 禁用踢线随用户管理批次复用）。
    pub async fn delete(&self, id_hash: &str) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM sessions WHERE id_hash = ?")
            .bind(id_hash)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}
