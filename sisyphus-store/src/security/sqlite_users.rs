//! 用户 repo（票 B2b-T1，ADR-0014）。
//!
//! 认证面：持久初始化状态、首建事务、计数、创建、按名/按 id 读取。用户管理
//! 面（票 B2b-T4）：全量列表、禁用/启用（禁用同事务级联删该用户全部
//! session 与 PAT——同秒踢线）、密码覆写（管理员代办重置 / 自助改密的
//! 落库点）。只禁用不物理删除，本 repo 不提供删除方法；历史操作人字段
//! 因此永不悬空。

use sqlx::SqlitePool;

use super::audit::{AuditEvent, AuditRepo};
use super::{StoreError, is_unique_violation, now_ms};

pub use crate::models::security::users::*;

/// 用户 repo：计数 / 创建 / 读取。
#[derive(Debug, Clone)]
pub struct UserRepo {
    pool: SqlitePool,
}

impl UserRepo {
    /// 以连接池构造。
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Persistent setup state; it never reopens when users are disabled or removed.
    pub async fn setup_needed(&self) -> Result<bool, StoreError> {
        let initialized: i64 =
            sqlx::query_scalar("SELECT initialized FROM instance_setup WHERE id = 1")
                .fetch_one(&self.pool)
                .await?;
        Ok(initialized == 0)
    }

    /// Claim setup, create the first administrator and record its audit event atomically.
    /// The conditional update is the first statement in the transaction, so concurrent
    /// requests serialize on SQLite's writer lock and only one can claim setup.
    pub async fn create_first_admin(
        &self,
        username: &str,
        password_hash: &str,
    ) -> Result<Option<User>, StoreError> {
        self.create_first_admin_with_policy(username, password_hash, None)
            .await
    }

    /// Include initial runtime settings in the same one-way Setup transaction.
    pub async fn create_first_admin_with_policy(
        &self,
        username: &str,
        password_hash: &str,
        runtime: Option<crate::instance_settings::RuntimePolicy>,
    ) -> Result<Option<User>, StoreError> {
        self.create_first_admin_with_settings(username, password_hash, runtime, None)
            .await
    }

    /// Complete Setup with storage in the same administrator transaction.
    pub async fn create_first_admin_with_storage(
        &self,
        username: &str,
        password_hash: &str,
        storage: Option<&crate::instance_settings::BuildStorageSettings>,
    ) -> Result<Option<User>, StoreError> {
        self.create_first_admin_with_settings(username, password_hash, None, storage)
            .await
    }

    /// Persist both initial groups and the first administrator atomically.
    pub async fn create_first_admin_with_settings(
        &self,
        username: &str,
        password_hash: &str,
        runtime: Option<crate::instance_settings::RuntimePolicy>,
        storage: Option<&crate::instance_settings::BuildStorageSettings>,
    ) -> Result<Option<User>, StoreError> {
        let now = now_ms();
        let mut tx = self.pool.begin().await?;
        let claimed = sqlx::query(
            "UPDATE instance_setup SET initialized = 1 WHERE id = 1 AND initialized = 0",
        )
        .execute(&mut *tx)
        .await?;
        if claimed.rows_affected() == 0 {
            tx.rollback().await?;
            return Ok(None);
        }

        if let Some(runtime) = runtime {
            sqlx::query("UPDATE instance_settings SET orphan_grace_minutes=?, poll_interval_minutes=?, retention_days=?, log_retention_days=? WHERE id=1")
                .bind(runtime.orphan_grace_minutes).bind(runtime.poll_interval_minutes)
                .bind(runtime.retention_days).bind(runtime.log_retention_days)
                .execute(&mut *tx).await?;
        }
        let result = sqlx::query(
            "INSERT INTO users (username, password_hash, is_admin, disabled, created_at, updated_at)
             VALUES (?, ?, 1, 0, ?, ?)",
        )
        .bind(username)
        .bind(password_hash)
        .bind(now)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        let detail = serde_json::json!({ "username": username }).to_string();
        AuditRepo::insert_on(
            &mut tx,
            now,
            username,
            AuditEvent::UserCreated,
            None,
            Some(&detail),
        )
        .await?;
        if let Some(storage) = storage {
            crate::instance_settings::build_storage::sqlite_write(&mut tx, storage).await?;
        }
        tx.commit().await?;

        Ok(Some(User {
            id: result.last_insert_rowid(),
            username: username.to_string(),
            password_hash: password_hash.to_string(),
            is_admin: true,
            disabled: false,
            created_at: now,
            updated_at: now,
        }))
    }

    /// 用户数（注册等现有路径使用；Setup 由独立状态判定）。
    pub async fn count(&self) -> Result<i64, StoreError> {
        let count = sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&self.pool)
            .await?;
        Ok(count)
    }

    /// 创建用户；用户名已存在返回 [`StoreError::Unique`]。
    pub async fn create(
        &self,
        username: &str,
        password_hash: &str,
        is_admin: bool,
    ) -> Result<User, StoreError> {
        let now = now_ms();
        let result = sqlx::query(
            "INSERT INTO users (username, password_hash, is_admin, disabled, created_at, updated_at)
             VALUES (?, ?, ?, 0, ?, ?)",
        )
        .bind(username)
        .bind(password_hash)
        .bind(is_admin)
        .bind(now)
        .bind(now)
        .execute(&self.pool)
        .await;

        let result = match result {
            Ok(result) => result,
            Err(e) if is_unique_violation(&e) => {
                return Err(StoreError::Unique(format!("用户名已存在：{username}")));
            }
            Err(e) => return Err(e.into()),
        };
        Ok(User {
            id: result.last_insert_rowid(),
            username: username.to_string(),
            password_hash: password_hash.to_string(),
            is_admin,
            disabled: false,
            created_at: now,
            updated_at: now,
        })
    }

    /// 按用户名取用户；不存在返回 `None`。
    pub async fn get_by_username(&self, username: &str) -> Result<Option<User>, StoreError> {
        sqlx::query_as::<_, (i64, String, String, i64, i64, i64, i64)>(
            "SELECT id, username, password_hash, is_admin, disabled, created_at, updated_at
             FROM users WHERE username = ?",
        )
        .bind(username)
        .fetch_optional(&self.pool)
        .await?
        .map(user_from_row)
        .transpose()
    }

    /// 按 id 取用户（认证路径：session 行 → 用户行）；不存在返回 `None`。
    pub async fn get_by_id(&self, id: i64) -> Result<Option<User>, StoreError> {
        sqlx::query_as::<_, (i64, String, String, i64, i64, i64, i64)>(
            "SELECT id, username, password_hash, is_admin, disabled, created_at, updated_at
             FROM users WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .map(user_from_row)
        .transpose()
    }

    /// 最小用户目录（票 B2b-T5）：仅 id + 用户名，供成员分配下拉。排除
    /// 已禁用用户（无认证面，分配角色无意义）；密码哈希等列不出库。
    pub async fn list_directory(&self) -> Result<Vec<(i64, String)>, StoreError> {
        let rows = sqlx::query_as::<_, (i64, String)>(
            "SELECT id, username FROM users WHERE disabled = 0 ORDER BY username",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// 全量用户列表（票 B2b-T4，全局 admin 管理面）：含已禁用——只禁用不
    /// 物理删除，禁用行仍要可见可管理；按用户名排序。密码哈希由 API 层
    /// 裁剪，不出响应。
    pub async fn list(&self) -> Result<Vec<User>, StoreError> {
        let rows = sqlx::query_as::<_, (i64, String, String, i64, i64, i64, i64)>(
            "SELECT id, username, password_hash, is_admin, disabled, created_at, updated_at
             FROM users ORDER BY username",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(user_from_row).collect()
    }

    /// 禁用 / 启用（票 B2b-T4，ADR-0014）：禁用在同一事务内级联删除该用户
    /// 全部 session 行与 PAT 行——旧 cookie 与旧令牌下一请求即 401，同秒
    /// 生效；启用只翻标志（禁用期凭据面已清空，用户以密码重新登录）。
    /// 用户行本身永不删除（历史操作人字段不悬空）。禁用最后一位仍启用的
    /// 全局管理员返回 [`StoreError::PreconditionFailed`]；计数条件与状态更新
    /// 在同一 UPDATE 中裁决，因此并发禁用不同管理员也不会把启用管理员数降为
    /// 零。目标不存在返回 `None`；幂等（重复禁用/启用同值无副作用差异）。
    pub async fn set_disabled(&self, id: i64, disabled: bool) -> Result<Option<User>, StoreError> {
        let now = now_ms();
        let mut tx = self.pool.begin().await?;
        let result = sqlx::query(
            "UPDATE users
             SET disabled = ?, updated_at = ?
             WHERE id = ?
               AND (
                   ? = 0
                   OR disabled = 1
                   OR is_admin = 0
                   OR (SELECT COUNT(*) FROM users WHERE is_admin = 1 AND disabled = 0) > 1
               )",
        )
        .bind(disabled)
        .bind(now)
        .bind(id)
        .bind(disabled)
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() == 0 {
            let target = sqlx::query_as::<_, (i64, String, String, i64, i64, i64, i64)>(
                "SELECT id, username, password_hash, is_admin, disabled, created_at, updated_at
                 FROM users WHERE id = ?",
            )
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(target) = target else {
                // 回滚而非 commit：空事务无写入差异，显式回滚语义更直白。
                tx.rollback().await?;
                return Ok(None);
            };
            let target = user_from_row(target)?;
            if disabled && target.is_admin && !target.disabled {
                tx.rollback().await?;
                return Err(StoreError::PreconditionFailed(
                    "不能禁用最后一位仍启用的全局管理员".into(),
                ));
            }
            tx.rollback().await?;
            return Ok(Some(target));
        }
        if disabled {
            sqlx::query("DELETE FROM sessions WHERE user_id = ?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM personal_access_tokens WHERE user_id = ?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        self.get_by_id(id).await
    }

    /// 覆写密码哈希（票 B2b-T4：管理员代办重置 / 自助改密的落库面）。
    /// 只换哈希不动凭据面：既有 session 与 PAT 不受密码变更牵连（各自有
    /// 独立吊销途径）。目标不存在返回 `false`。
    pub async fn set_password(&self, id: i64, password_hash: &str) -> Result<bool, StoreError> {
        let result = sqlx::query("UPDATE users SET password_hash = ?, updated_at = ? WHERE id = ?")
            .bind(password_hash)
            .bind(now_ms())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }
}

fn user_from_row(row: (i64, String, String, i64, i64, i64, i64)) -> Result<User, StoreError> {
    Ok(User {
        id: row.0,
        username: row.1,
        password_hash: row.2,
        is_admin: row.3 != 0,
        disabled: row.4 != 0,
        created_at: row.5,
        updated_at: row.6,
    })
}
