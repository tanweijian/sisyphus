//! PostgreSQL user, PAT and audit repositories.

use crate::{
    database::{StoreError, now_ms},
    security::{
        audit::{AuditEntry, AuditQuery},
        tokens::PatRow,
    },
};
use sqlx::{PgPool, Row};

type AuditTuple = (i64, i64, String, String, Option<String>, Option<String>);

/// PostgreSQL user, PAT and audit business repository.
#[derive(Debug, Clone)]
pub struct PostgresIdentity {
    pool: PgPool,
}

fn unique(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(|db| db.code().as_deref() == Some("23505"))
}

impl PostgresIdentity {
    /// Compose the repository from an already migrated PostgreSQL pool.
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Resolve a nonexpired PAT and its active owner.
    pub async fn find_valid_pat(
        &self,
        token_hash: &str,
        now: i64,
    ) -> Result<Option<crate::security::users::User>, StoreError> {
        let row = sqlx::query("SELECT u.id, u.username, u.password_hash, u.is_admin, u.disabled, u.created_at, u.updated_at FROM personal_access_tokens t JOIN users u ON u.id = t.user_id WHERE t.token_hash = $1 AND (t.expires_at IS NULL OR t.expires_at > $2)")
            .bind(token_hash).bind(now).fetch_optional(&self.pool).await?;
        row.map(user)
            .transpose()
            .map(|user| user.filter(|u| !u.disabled))
    }

    /// Insert a personal access token row.
    pub async fn insert_pat(
        &self,
        user_id: i64,
        name: &str,
        token_hash: &str,
        expires_at: Option<i64>,
        created_at: i64,
    ) -> Result<PatRow, StoreError> {
        let row = sqlx::query("INSERT INTO personal_access_tokens (user_id, name, token_hash, expires_at, created_at) VALUES ($1, $2, $3, $4, $5) RETURNING id, user_id, name, token_hash, expires_at, created_at")
            .bind(user_id).bind(name).bind(token_hash).bind(expires_at).bind(created_at).fetch_one(&self.pool).await;
        let row = match row {
            Ok(row) => row,
            Err(error) if unique(&error) => {
                return Err(StoreError::Unique(
                    "token 哈希撞唯一约束（随机碰撞，概率上不可达）".into(),
                ));
            }
            Err(error) => return Err(error.into()),
        };
        Ok(PatRow {
            id: row.try_get("id")?,
            user_id: row.try_get("user_id")?,
            name: row.try_get("name")?,
            token_hash: row.try_get("token_hash")?,
            expires_at: row.try_get("expires_at")?,
            created_at: row.try_get("created_at")?,
        })
    }

    /// List a user's personal access tokens without exposing their values.
    pub async fn list_pats(&self, user_id: i64) -> Result<Vec<PatRow>, StoreError> {
        let rows = sqlx::query("SELECT id, user_id, name, token_hash, expires_at, created_at FROM personal_access_tokens WHERE user_id = $1 ORDER BY created_at, id")
            .bind(user_id).fetch_all(&self.pool).await?;
        rows.into_iter()
            .map(|row| {
                Ok(PatRow {
                    id: row.try_get("id")?,
                    user_id: row.try_get("user_id")?,
                    name: row.try_get("name")?,
                    token_hash: row.try_get("token_hash")?,
                    expires_at: row.try_get("expires_at")?,
                    created_at: row.try_get("created_at")?,
                })
            })
            .collect()
    }

    /// Find and revoke a token owned by a user.
    pub async fn revoke_pat(&self, user_id: i64, id: i64) -> Result<Option<PatRow>, StoreError> {
        let row = sqlx::query("DELETE FROM personal_access_tokens WHERE id = $1 AND user_id = $2 RETURNING id, user_id, name, token_hash, expires_at, created_at")
            .bind(id).bind(user_id).fetch_optional(&self.pool).await?;
        row.map(|row| {
            Ok(PatRow {
                id: row.try_get("id")?,
                user_id: row.try_get("user_id")?,
                name: row.try_get("name")?,
                token_hash: row.try_get("token_hash")?,
                expires_at: row.try_get("expires_at")?,
                created_at: row.try_get("created_at")?,
            })
        })
        .transpose()
    }

    /// Append an audit event without changing historical entries.
    pub async fn audit(
        &self,
        ts: i64,
        actor: &str,
        event_type: &str,
        project_name: Option<&str>,
        detail: Option<&str>,
    ) -> Result<(), StoreError> {
        sqlx::query("INSERT INTO audit_log (ts, actor, event_type, project_name, detail) VALUES ($1, $2, $3, $4, $5)")
            .bind(ts).bind(actor).bind(event_type).bind(project_name).bind(detail).execute(&self.pool).await?;
        Ok(())
    }

    /// Query historical audit events using the shared filter and ordering.
    pub async fn query_audit(
        &self,
        filter: &AuditQuery,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<AuditEntry>, StoreError> {
        let rows: Vec<AuditTuple> = sqlx::query_as(
            "SELECT id, ts, actor, event_type, project_name, detail FROM audit_log WHERE ($1::BIGINT IS NULL OR ts >= $1) AND ($2::BIGINT IS NULL OR ts <= $2) AND ($3::TEXT IS NULL OR actor = $3) AND ($4::TEXT IS NULL OR project_name = $4) AND ($5::TEXT IS NULL OR event_type = $5) ORDER BY ts DESC, id DESC LIMIT $6 OFFSET $7")
            .bind(filter.since).bind(filter.until).bind(filter.user.as_deref()).bind(filter.project.as_deref())
            .bind(filter.event.as_deref()).bind(limit).bind(offset).fetch_all(&self.pool).await?;
        Ok(rows
            .into_iter()
            .map(|(id, ts, actor, event, project_name, detail)| AuditEntry {
                id,
                ts,
                actor,
                event,
                project_name,
                detail,
            })
            .collect())
    }

    /// Look up a user by their unique login name.
    pub async fn user_by_name(
        &self,
        username: &str,
    ) -> Result<Option<crate::security::users::User>, StoreError> {
        let row = sqlx::query("SELECT id, username, password_hash, is_admin, disabled, created_at, updated_at FROM users WHERE username = $1")
            .bind(username).fetch_optional(&self.pool).await?;
        row.map(|row| {
            Ok(crate::security::users::User {
                id: row.try_get("id")?,
                username: row.try_get("username")?,
                password_hash: row.try_get("password_hash")?,
                is_admin: row.try_get("is_admin")?,
                disabled: row.try_get("disabled")?,
                created_at: row.try_get("created_at")?,
                updated_at: row.try_get("updated_at")?,
            })
        })
        .transpose()
    }

    /// Look up a user by its stable id.
    pub async fn user_by_id(
        &self,
        id: i64,
    ) -> Result<Option<crate::security::users::User>, StoreError> {
        let row = sqlx::query("SELECT id, username, password_hash, is_admin, disabled, created_at, updated_at FROM users WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.map(user).transpose()
    }

    /// List all users, including disabled accounts.
    pub async fn list_users(&self) -> Result<Vec<crate::security::users::User>, StoreError> {
        let rows = sqlx::query("SELECT id, username, password_hash, is_admin, disabled, created_at, updated_at FROM users ORDER BY username")
            .fetch_all(&self.pool).await?;
        rows.into_iter().map(user).collect()
    }

    /// List active users available for project membership.
    pub async fn list_user_directory(&self) -> Result<Vec<(i64, String)>, StoreError> {
        sqlx::query_as("SELECT id, username FROM users WHERE disabled = FALSE ORDER BY username")
            .fetch_all(&self.pool)
            .await
            .map_err(Into::into)
    }

    /// Persist an opaque password hash for a new user.
    pub async fn create_user(
        &self,
        username: &str,
        password_hash: &str,
        is_admin: bool,
    ) -> Result<crate::security::users::User, StoreError> {
        let now = now_ms();
        let row = sqlx::query("INSERT INTO users (username, password_hash, is_admin, disabled, created_at, updated_at) VALUES ($1, $2, $3, FALSE, $4, $4) RETURNING id, username, password_hash, is_admin, disabled, created_at, updated_at")
            .bind(username).bind(password_hash).bind(is_admin).bind(now).fetch_one(&self.pool).await;
        match row {
            Ok(row) => user(row),
            Err(error) if unique(&error) => {
                Err(StoreError::Unique(format!("用户名已存在：{username}")))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Disable or enable a user; disabling revokes sessions and PATs atomically.
    pub async fn set_user_disabled(
        &self,
        id: i64,
        disabled: bool,
    ) -> Result<Option<crate::security::users::User>, StoreError> {
        let mut tx = self.pool.begin().await?;
        if disabled {
            // Lock active administrators to serialize competing disables.
            let admins: Vec<i64> = sqlx::query_scalar("SELECT id FROM users WHERE is_admin = TRUE AND disabled = FALSE ORDER BY id FOR UPDATE")
                .fetch_all(&mut *tx).await?;
            let target: Option<(bool, bool)> =
                sqlx::query_as("SELECT is_admin, disabled FROM users WHERE id = $1 FOR UPDATE")
                    .bind(id)
                    .fetch_optional(&mut *tx)
                    .await?;
            if target == Some((true, false)) && admins.len() <= 1 {
                return Err(StoreError::PreconditionFailed(
                    "不能禁用最后一位全局管理员".into(),
                ));
            }
        }
        let row = sqlx::query("UPDATE users SET disabled = $1, updated_at = GREATEST(updated_at + 1, $2) WHERE id = $3 RETURNING id, username, password_hash, is_admin, disabled, created_at, updated_at")
            .bind(disabled).bind(now_ms()).bind(id).fetch_optional(&mut *tx).await?;
        if disabled {
            sqlx::query("DELETE FROM sessions WHERE user_id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM personal_access_tokens WHERE user_id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        row.map(user).transpose()
    }

    /// Replace the stored opaque password hash.
    pub async fn set_user_password(
        &self,
        id: i64,
        password_hash: &str,
    ) -> Result<bool, StoreError> {
        Ok(sqlx::query("UPDATE users SET password_hash = $1, updated_at = GREATEST(updated_at + 1, $2) WHERE id = $3")
            .bind(password_hash).bind(now_ms()).bind(id).execute(&self.pool).await?.rows_affected() > 0)
    }
}

fn user(row: sqlx::postgres::PgRow) -> Result<crate::security::users::User, StoreError> {
    Ok(crate::security::users::User {
        id: row.try_get("id")?,
        username: row.try_get("username")?,
        password_hash: row.try_get("password_hash")?,
        is_admin: row.try_get("is_admin")?,
        disabled: row.try_get("disabled")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}
