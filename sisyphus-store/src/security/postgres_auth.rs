//! PostgreSQL Setup, login and session repositories.

use crate::database::StoreError;
use crate::{database::now_ms, postgres::PgError, security::users::User};
use sqlx::{PgPool, Row};

fn unique(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(|error| error.is_unique_violation())
}

/// PostgreSQL Setup and login persistence over an infrastructure pool.
#[derive(Debug, Clone)]
pub struct PostgresAuth {
    pool: PgPool,
}

impl PostgresAuth {
    /// Compose the repository from an already migrated PostgreSQL pool.
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Whether the installation has not yet been initialized.
    pub async fn setup_needed(&self) -> Result<bool, PgError> {
        sqlx::query_scalar("SELECT NOT initialized FROM instance_setup WHERE id = 1")
            .fetch_one(&self.pool)
            .await
            .map_err(|e| PgError::Query(e.to_string()))
    }

    /// Bind a prepared database without marking Setup complete or creating users.
    pub async fn bind_installation(&self, installation_id: &str) -> Result<(), PgError> {
        let bound = sqlx::query("INSERT INTO instance_identity (id, installation_id) VALUES (1, $1) ON CONFLICT (id) DO UPDATE SET installation_id = EXCLUDED.installation_id WHERE instance_identity.installation_id = EXCLUDED.installation_id")
            .bind(installation_id).execute(&self.pool).await.map_err(|e| PgError::Identity(e.to_string()))?;
        if bound.rows_affected() != 1 {
            return Err(PgError::Identity("本地安装身份与数据库不匹配".into()));
        }
        Ok(())
    }

    /// Atomically claim Setup, create its administrator and record the audit event.
    pub async fn create_first_admin(
        &self,
        username: &str,
        hash: &str,
        installation_id: &str,
    ) -> Result<bool, PgError> {
        self.create_first_admin_with_policy(username, hash, installation_id, None)
            .await
    }

    /// Include initial runtime settings in the same one-way Setup transaction.
    pub async fn create_first_admin_with_policy(
        &self,
        username: &str,
        hash: &str,
        installation_id: &str,
        runtime: Option<crate::instance_settings::RuntimePolicy>,
    ) -> Result<bool, PgError> {
        self.create_first_admin_with_settings(username, hash, installation_id, runtime, None)
            .await
    }

    /// Complete Setup with storage in the same administrator transaction.
    pub async fn create_first_admin_with_storage(
        &self,
        username: &str,
        hash: &str,
        installation_id: &str,
        storage: Option<&crate::instance_settings::BuildStorageSettings>,
    ) -> Result<bool, PgError> {
        self.create_first_admin_with_settings(username, hash, installation_id, None, storage)
            .await
    }

    /// Persist both initial groups and the first administrator atomically.
    pub async fn create_first_admin_with_settings(
        &self,
        username: &str,
        hash: &str,
        installation_id: &str,
        runtime: Option<crate::instance_settings::RuntimePolicy>,
        storage: Option<&crate::instance_settings::BuildStorageSettings>,
    ) -> Result<bool, PgError> {
        let now = now_ms();
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| PgError::Query(e.to_string()))?;
        let claimed = sqlx::query(
            "UPDATE instance_setup SET initialized = TRUE WHERE id = 1 AND initialized = FALSE",
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| PgError::Query(e.to_string()))?;
        if claimed.rows_affected() == 0 {
            tx.rollback()
                .await
                .map_err(|e| PgError::Query(e.to_string()))?;
            return Ok(false);
        }
        if let Some(runtime) = runtime {
            sqlx::query("UPDATE instance_settings SET orphan_grace_minutes=$1, poll_interval_minutes=$2, retention_days=$3, log_retention_days=$4 WHERE id=1")
                .bind(runtime.orphan_grace_minutes).bind(runtime.poll_interval_minutes)
                .bind(runtime.retention_days).bind(runtime.log_retention_days)
                .execute(&mut *tx).await.map_err(|e| PgError::Query(e.to_string()))?;
        }
        let bound = sqlx::query("INSERT INTO instance_identity (id, installation_id) VALUES (1, $1) ON CONFLICT (id) DO UPDATE SET installation_id = EXCLUDED.installation_id WHERE instance_identity.installation_id = EXCLUDED.installation_id")
            .bind(installation_id).execute(&mut *tx).await.map_err(|e| PgError::Identity(e.to_string()))?;
        if bound.rows_affected() != 1 {
            return Err(PgError::Identity("本地安装身份与数据库不匹配".into()));
        }
        sqlx::query("INSERT INTO users (username, password_hash, is_admin, disabled, created_at, updated_at) VALUES ($1, $2, TRUE, FALSE, $3, $3)")
            .bind(username).bind(hash).bind(now).execute(&mut *tx).await.map_err(|e| PgError::Query(e.to_string()))?;
        let detail = serde_json::json!({"username": username}).to_string();
        sqlx::query("INSERT INTO audit_log (ts, actor, event_type, detail) VALUES ($1, $2, 'user_created', $3)")
            .bind(now).bind(username).bind(detail).execute(&mut *tx).await.map_err(|e| PgError::Query(e.to_string()))?;
        if let Some(storage) = storage {
            crate::instance_settings::build_storage::postgres_write(&mut tx, storage)
                .await
                .map_err(|_| PgError::Query("存储设置保存失败".into()))?;
        }
        tx.commit()
            .await
            .map_err(|e| PgError::Query(e.to_string()))?;
        Ok(true)
    }

    /// Look up a user for password authentication.
    pub async fn user_by_name(&self, username: &str) -> Result<Option<User>, PgError> {
        let row = sqlx::query("SELECT id, username, password_hash, is_admin, disabled, created_at, updated_at FROM users WHERE username = $1")
            .bind(username).fetch_optional(&self.pool).await.map_err(|e| PgError::Query(e.to_string()))?;
        row.map(|row| {
            Ok(User {
                id: row
                    .try_get("id")
                    .map_err(|e: sqlx::Error| PgError::Query(e.to_string()))?,
                username: row
                    .try_get("username")
                    .map_err(|e: sqlx::Error| PgError::Query(e.to_string()))?,
                password_hash: row
                    .try_get("password_hash")
                    .map_err(|e: sqlx::Error| PgError::Query(e.to_string()))?,
                is_admin: row
                    .try_get("is_admin")
                    .map_err(|e: sqlx::Error| PgError::Query(e.to_string()))?,
                disabled: row
                    .try_get("disabled")
                    .map_err(|e: sqlx::Error| PgError::Query(e.to_string()))?,
                created_at: row
                    .try_get("created_at")
                    .map_err(|e: sqlx::Error| PgError::Query(e.to_string()))?,
                updated_at: row
                    .try_get("updated_at")
                    .map_err(|e: sqlx::Error| PgError::Query(e.to_string()))?,
            })
        })
        .transpose()
    }

    /// Insert a persisted session hash.
    pub async fn insert_session(
        &self,
        id_hash: &str,
        user_id: i64,
        expires_at: i64,
        remember_me: bool,
    ) -> Result<(), PgError> {
        sqlx::query("INSERT INTO sessions (id_hash, user_id, created_at, expires_at, remember_me) VALUES ($1, $2, $3, $4, $5)")
            .bind(id_hash).bind(user_id).bind(now_ms()).bind(expires_at).bind(remember_me)
            .execute(&self.pool).await.map_err(|e| PgError::Query(e.to_string()))?;
        Ok(())
    }

    /// Insert a session using the application seam's deterministic clock.
    pub async fn insert_session_at(
        &self,
        id_hash: &str,
        user_id: i64,
        created_at: i64,
        expires_at: i64,
        remember_me: bool,
    ) -> Result<(), StoreError> {
        let result = sqlx::query("INSERT INTO sessions (id_hash, user_id, created_at, expires_at, remember_me) VALUES ($1, $2, $3, $4, $5)")
            .bind(id_hash)
            .bind(user_id)
            .bind(created_at)
            .bind(expires_at)
            .bind(remember_me)
            .execute(&self.pool)
            .await;
        match result {
            Ok(_) => Ok(()),
            Err(error) if unique(&error) => Err(StoreError::Unique("session id 已存在".into())),
            Err(error) => Err(error.into()),
        }
    }

    /// Record a login attempt without disclosing whether the account exists.
    pub async fn record_login(
        &self,
        username: &str,
        success: bool,
        at: i64,
    ) -> Result<(), PgError> {
        let event = if success {
            "login_success"
        } else {
            "login_failure"
        };
        sqlx::query("INSERT INTO audit_log (ts, actor, event_type) VALUES ($1, $2, $3)")
            .bind(at)
            .bind(username)
            .bind(event)
            .execute(&self.pool)
            .await
            .map_err(|e| PgError::Query(e.to_string()))?;
        Ok(())
    }

    /// Authenticate a session and extend its expiry.
    pub async fn session_user(&self, id_hash: &str) -> Result<Option<User>, PgError> {
        let row = sqlx::query("SELECT u.id, u.username, u.password_hash, u.is_admin, u.disabled, u.created_at, u.updated_at, s.remember_me FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.id_hash = $1 AND s.expires_at > $2")
            .bind(id_hash).bind(now_ms()).fetch_optional(&self.pool).await.map_err(|e| PgError::Query(e.to_string()))?;
        let Some(row) = row else { return Ok(None) };
        let disabled: bool = row
            .try_get("disabled")
            .map_err(|e: sqlx::Error| PgError::Query(e.to_string()))?;
        if disabled {
            return Ok(None);
        }
        let remember_me: bool = row
            .try_get("remember_me")
            .map_err(|e: sqlx::Error| PgError::Query(e.to_string()))?;
        let expires = now_ms() + if remember_me { 30 } else { 7 } * 24 * 60 * 60 * 1000;
        sqlx::query("UPDATE sessions SET expires_at = $1 WHERE id_hash = $2")
            .bind(expires)
            .bind(id_hash)
            .execute(&self.pool)
            .await
            .map_err(|e| PgError::Query(e.to_string()))?;
        Ok(Some(User {
            id: row
                .try_get("id")
                .map_err(|e: sqlx::Error| PgError::Query(e.to_string()))?,
            username: row
                .try_get("username")
                .map_err(|e: sqlx::Error| PgError::Query(e.to_string()))?,
            password_hash: row
                .try_get("password_hash")
                .map_err(|e: sqlx::Error| PgError::Query(e.to_string()))?,
            is_admin: row
                .try_get("is_admin")
                .map_err(|e: sqlx::Error| PgError::Query(e.to_string()))?,
            disabled,
            created_at: row
                .try_get("created_at")
                .map_err(|e: sqlx::Error| PgError::Query(e.to_string()))?,
            updated_at: row
                .try_get("updated_at")
                .map_err(|e: sqlx::Error| PgError::Query(e.to_string()))?,
        }))
    }

    /// Authenticate a session at a caller-supplied time and extend its sliding expiry.
    pub async fn session_user_at(
        &self,
        id_hash: &str,
        now: i64,
        session_expires_at: i64,
        remembered_expires_at: i64,
    ) -> Result<Option<(User, bool)>, StoreError> {
        let row = sqlx::query("SELECT u.id, u.username, u.password_hash, u.is_admin, u.disabled, u.created_at, u.updated_at, s.remember_me FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.id_hash = $1 AND s.expires_at > $2")
            .bind(id_hash)
            .bind(now)
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = row else { return Ok(None) };
        let disabled: bool = row.try_get("disabled")?;
        if disabled {
            return Ok(None);
        }
        let remember_me: bool = row.try_get("remember_me")?;
        let expires_at = if remember_me {
            remembered_expires_at
        } else {
            session_expires_at
        };
        sqlx::query("UPDATE sessions SET expires_at = $1 WHERE id_hash = $2")
            .bind(expires_at)
            .bind(id_hash)
            .execute(&self.pool)
            .await?;
        Ok(Some((
            User {
                id: row.try_get("id")?,
                username: row.try_get("username")?,
                password_hash: row.try_get("password_hash")?,
                is_admin: row.try_get("is_admin")?,
                disabled,
                created_at: row.try_get("created_at")?,
                updated_at: row.try_get("updated_at")?,
            },
            remember_me,
        )))
    }

    /// End a session immediately.
    pub async fn delete_session(&self, id_hash: &str) -> Result<(), PgError> {
        sqlx::query("DELETE FROM sessions WHERE id_hash = $1")
            .bind(id_hash)
            .execute(&self.pool)
            .await
            .map_err(|e| PgError::Query(e.to_string()))?;
        Ok(())
    }
}
