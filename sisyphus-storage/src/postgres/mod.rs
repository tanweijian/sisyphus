//! PostgreSQL adapter for installation, authentication and audit persistence.

use std::{path::Path, time::Duration};

use sqlx::{
    PgConnection, PgPool, Row,
    migrate::Migrator,
    postgres::{PgConnectOptions, PgPoolOptions, PgSslMode},
};

use crate::{database::now_ms, security::users::User};

pub mod artifacts;
pub mod cleanup;
pub mod consistency;
pub mod deletions;
pub mod execution;
pub mod logs;
pub mod management;
pub mod s3_identity;

/// Acquire object-operation locks before pool connections, so waiting uploads cannot
/// exhaust the pool needed by an active publisher. The runtime supports one Server.
pub(super) async fn lock_build_objects(build_id: i64) -> tokio::sync::OwnedMutexGuard<()> {
    type Locks = std::collections::HashMap<i64, std::sync::Weak<tokio::sync::Mutex<()>>>;
    static LOCKS: std::sync::LazyLock<std::sync::Mutex<Locks>> =
        std::sync::LazyLock::new(|| std::sync::Mutex::new(Locks::new()));
    let lock = {
        let mut locks = LOCKS.lock().unwrap_or_else(|poison| poison.into_inner());
        locks.retain(|_, value| value.strong_count() > 0);
        match locks.get(&build_id).and_then(std::sync::Weak::upgrade) {
            Some(lock) => lock,
            None => {
                let lock = std::sync::Arc::new(tokio::sync::Mutex::new(()));
                locks.insert(build_id, std::sync::Arc::downgrade(&lock));
                lock
            }
        }
    };
    lock.lock_owned().await
}

/// PostgreSQL connection fields. The adapter never renders credentials.
#[derive(Clone)]
pub struct Connection {
    /// Hostname or IP address.
    pub host: String,
    /// TCP port.
    pub port: u16,
    /// Database name.
    pub database: String,
    /// Dedicated application account.
    pub username: String,
    /// Account password.
    pub password: String,
    /// Whether full certificate and hostname verification is required.
    pub verify_tls: bool,
    /// Optional trusted CA certificate file.
    pub ca_path: Option<std::path::PathBuf>,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("database", &self.database)
            .field("username", &self.username)
            .field("password", &"***")
            .field("verify_tls", &self.verify_tls)
            .field("ca_path", &self.ca_path)
            .finish()
    }
}

/// Connection and schema errors are categorized without echoing credentials.
#[derive(Debug)]
pub enum PgError {
    /// Connection or TLS handshake failed.
    Connect(String),
    /// Application account cannot create tables in the application schema.
    Privilege(String),
    /// Forward migration failed.
    Migration(String),
    /// Local and database installation identities disagree.
    Identity(String),
    /// Local identity file could not be read or written.
    Io(std::io::Error),
    /// An authentication query failed.
    Query(String),
}

impl std::fmt::Display for PgError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connect(e) => write!(f, "PostgreSQL 连接失败：{e}"),
            Self::Privilege(e) => write!(f, "PostgreSQL schema 权限不足：{e}"),
            Self::Migration(e) => write!(f, "PostgreSQL 迁移失败：{e}"),
            Self::Identity(e) => write!(f, "安装身份不匹配：{e}"),
            Self::Io(e) => write!(f, "安装身份文件 IO 失败：{e}"),
            Self::Query(e) => write!(f, "PostgreSQL 查询失败：{e}"),
        }
    }
}

impl std::error::Error for PgError {}

/// PostgreSQL authentication and Setup repository.
#[derive(Clone, Debug)]
pub struct PgStore {
    pool: PgPool,
}

impl PgStore {
    /// Internal maintenance queries share the installation's pool.
    pub fn pool_for_maintenance(&self) -> &PgPool {
        &self.pool
    }
    /// Artifact metadata for this installation.
    pub fn artifacts(&self, retention_days: i64) -> artifacts::ArtifactMetadataRepo {
        artifacts::ArtifactMetadataRepo::new(self.pool.clone(), retention_days)
    }

    /// Persisted deletion jobs for artifacts and projects.
    pub fn deletions(&self) -> deletions::DeletionRepo {
        deletions::DeletionRepo::new(self.pool.clone())
    }

    /// Record and validate the S3 backend identity before using object references.
    pub fn s3_identity(&self) -> s3_identity::S3IdentityRepository {
        s3_identity::S3IdentityRepository::new(self.pool.clone())
    }

    /// Live log chunks for this installation.
    pub fn log_chunks(&self) -> logs::ChunkRepository {
        logs::ChunkRepository::new(self.pool.clone())
    }

    /// Archive index and local archive body paths for this installation.
    pub fn log_archives(&self, data_dir: &Path) -> logs::log_archives::LocalLogArchiveStore {
        logs::log_archives::LocalLogArchiveStore::new(
            self.pool.clone(),
            data_dir.join("log-archives"),
        )
    }

    /// Check metadata against local and S3 objects without changing either backend.
    pub async fn check_consistency(
        &self,
        root: &Path,
        s3: Option<&crate::object_store::S3Client>,
        deep_hash: bool,
    ) -> Result<consistency::ConsistencyReport, crate::database::StoreError> {
        consistency::run(&self.pool, root, s3, deep_hash).await
    }

    /// Delete a terminal build's retained local data and archive bodies.
    pub async fn delete_build_data(
        &self,
        root: &Path,
        build_id: i64,
        s3: Option<&crate::object_store::S3Client>,
    ) -> Result<cleanup::CleanupReport, crate::database::StoreError> {
        cleanup::delete_build_data_with_s3(&self.pool, root, build_id, s3).await
    }

    /// Remove archive bodies already marked permanently lost.
    pub async fn cleanup_lost_archives(
        &self,
        s3: Option<&crate::object_store::S3Client>,
    ) -> Result<(), crate::database::StoreError> {
        cleanup::cleanup_lost_archives(&self.pool, s3).await
    }

    /// Run the normal daily retention policy.
    pub async fn run_daily_cleanup(
        &self,
        root: std::path::PathBuf,
        retention: i64,
        log_retention: i64,
        s3: Option<std::sync::Arc<crate::object_store::S3Client>>,
    ) {
        cleanup::run_daily_cleanup_with_log_retention(
            self.pool.clone(),
            root,
            retention,
            log_retention,
            s3,
        )
        .await
    }

    /// Project and administration repositories backed by this installation.
    pub fn management(&self) -> management::ManagementStore {
        management::ManagementStore::new(self.pool.clone())
    }

    /// Agent registration, builds, jobs and upgrade metadata for this installation.
    pub fn execution(&self) -> execution::ExecutionStore {
        execution::ExecutionStore::new(self.pool.clone())
    }
}

/// Holds the database advisory lock for the lifetime of one Server process.
pub struct InstanceLock(PgConnection);

impl Drop for InstanceLock {
    fn drop(&mut self) {
        // PostgreSQL releases the session lock when this connection closes.
        let _ = &self.0;
    }
}

fn options(connection: &Connection) -> PgConnectOptions {
    let mut opts = PgConnectOptions::new()
        .host(&connection.host)
        .port(connection.port)
        .database(&connection.database)
        .username(&connection.username)
        .password(&connection.password)
        .options([("search_path", "public")])
        .ssl_mode(if connection.verify_tls {
            PgSslMode::VerifyFull
        } else {
            PgSslMode::Disable
        });
    if let Some(ca) = &connection.ca_path {
        opts = opts.ssl_root_cert(ca);
    }
    opts
}

pub(crate) async fn connect(connection: &Connection) -> Result<PgPool, PgError> {
    PgPoolOptions::new()
        .max_connections(5)
        .acquire_timeout(Duration::from_secs(8))
        .connect_with(options(connection))
        .await
        .map_err(|e| PgError::Connect(e.to_string()))
}

pub(crate) async fn ensure_application_account(pool: &PgPool) -> Result<(), PgError> {
    let is_superuser: bool =
        sqlx::query_scalar("SELECT rolsuper FROM pg_catalog.pg_roles WHERE rolname = current_user")
            .fetch_one(pool)
            .await
            .map_err(|e| PgError::Connect(e.to_string()))?;
    if is_superuser {
        return Err(PgError::Privilege("请使用非超级用户的专用应用账号".into()));
    }
    Ok(())
}

impl PgStore {
    /// Refuse a second Server attached to the same PostgreSQL database.
    pub async fn acquire_instance_lock(&self) -> Result<InstanceLock, PgError> {
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(|e| PgError::Connect(e.to_string()))?;
        let acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(1936287078, 1)")
            .fetch_one(&mut *connection)
            .await
            .map_err(|e| PgError::Query(e.to_string()))?;
        if !acquired {
            return Err(PgError::Identity(
                "另一个 Server 已占用该 PostgreSQL 数据库".into(),
            ));
        }
        // A pooled connection could be reused and inadvertently keep the lock alive.
        // Detach it from the pool so dropping InstanceLock closes the session.
        Ok(InstanceLock(connection.detach()))
    }
    /// Verify connection, TLS and CREATE privilege without retaining probe data.
    pub async fn probe(connection: &Connection) -> Result<(), PgError> {
        let database = crate::database::PostgresDatabase::connect(connection).await?;
        let pool = database.pool();
        let mut tx = pool
            .begin()
            .await
            .map_err(|e| PgError::Connect(e.to_string()))?;
        // The identifier is generated only from process id and timestamp digits.
        // All DDL is rolled back, including the index.
        let table = format!(
            "public.sisyphus_setup_probe_{}_{}",
            std::process::id(),
            now_ms()
        );
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "CREATE TABLE {table} (id INTEGER)"
        )))
        .execute(&mut *tx)
        .await
        .map_err(|e| PgError::Privilege(e.to_string()))?;
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE INDEX ON {table} (id)")))
            .execute(&mut *tx)
            .await
            .map_err(|e| PgError::Privilege(e.to_string()))?;
        tx.rollback()
            .await
            .map_err(|e| PgError::Privilege(e.to_string()))?;
        pool.close().await;
        Ok(())
    }

    /// Connect, apply forward migrations, and verify local installation identity.
    pub async fn open(
        connection: &Connection,
        identity_path: &Path,
        completed: bool,
        migrations: &Migrator,
    ) -> Result<Self, PgError> {
        let database = crate::database::PostgresDatabase::connect(connection).await?;
        let pool = database.pool();
        let identity_table: Option<String> =
            sqlx::query_scalar("SELECT to_regclass('public.instance_identity')::text")
                .fetch_one(pool)
                .await
                .map_err(|e| PgError::Query(e.to_string()))?;
        if completed && identity_table.is_none() {
            return Err(PgError::Identity("已初始化实例不能连接空数据库".into()));
        }
        if identity_table.is_some() {
            let database_id: Option<String> = sqlx::query_scalar(
                "SELECT installation_id FROM public.instance_identity WHERE id = 1",
            )
            .fetch_optional(pool)
            .await
            .map_err(|e| PgError::Query(e.to_string()))?;
            if let Some(database_id) = database_id {
                let local_id = std::fs::read_to_string(identity_path)
                    .map_err(|_| PgError::Identity("缺少本地 installation.id 文件".into()))?;
                if local_id.trim() != database_id {
                    return Err(PgError::Identity(
                        "本地 data dir 与目标数据库不是同一安装".into(),
                    ));
                }
            } else if completed {
                return Err(PgError::Identity("已初始化实例不能连接空数据库".into()));
            }
        }
        database.migrate(migrations).await?;
        let store = Self {
            pool: database.into_pool(),
        };
        store.verify_identity(identity_path, completed).await?;
        Ok(store)
    }

    async fn verify_identity(&self, identity_path: &Path, completed: bool) -> Result<(), PgError> {
        let database_id: Option<String> =
            sqlx::query_scalar("SELECT installation_id FROM instance_identity WHERE id = 1")
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| PgError::Query(e.to_string()))?;
        let local_id = if identity_path.is_file() {
            Some(
                std::fs::read_to_string(identity_path)
                    .map_err(PgError::Io)?
                    .trim()
                    .to_owned(),
            )
        } else {
            None
        };
        match (local_id, database_id) {
            (Some(local), Some(database)) if local == database => Ok(()),
            (None, None) => Ok(()),
            (Some(_), None) if !completed && self.setup_needed().await? => Ok(()),
            _ => Err(PgError::Identity(
                "本地 data dir 与目标数据库不是同一安装".into(),
            )),
        }
    }

    /// Whether the first administrator still needs creation.
    pub async fn setup_needed(&self) -> Result<bool, PgError> {
        sqlx::query_scalar("SELECT NOT initialized FROM instance_setup WHERE id = 1")
            .fetch_one(&self.pool)
            .await
            .map_err(|e| PgError::Query(e.to_string()))
    }

    /// Atomically claim Setup, create its administrator and record the audit event.
    pub async fn create_first_admin(
        &self,
        username: &str,
        hash: &str,
        installation_id: &str,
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
        sqlx::query("INSERT INTO instance_identity (id, installation_id) VALUES (1, $1) ON CONFLICT (id) DO UPDATE SET installation_id = EXCLUDED.installation_id WHERE instance_identity.installation_id = EXCLUDED.installation_id")
            .bind(installation_id).execute(&mut *tx).await.map_err(|e| PgError::Identity(e.to_string()))?;
        sqlx::query("INSERT INTO users (username, password_hash, is_admin, disabled, created_at, updated_at) VALUES ($1, $2, TRUE, FALSE, $3, $3)")
            .bind(username).bind(hash).bind(now).execute(&mut *tx).await.map_err(|e| PgError::Query(e.to_string()))?;
        let detail = serde_json::json!({"username": username}).to_string();
        sqlx::query("INSERT INTO audit_log (ts, actor, event_type, detail) VALUES ($1, $2, 'user_created', $3)")
            .bind(now).bind(username).bind(detail).execute(&mut *tx).await.map_err(|e| PgError::Query(e.to_string()))?;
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
