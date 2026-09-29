//! PostgreSQL connection, privilege probe and session lock infrastructure.

use std::time::Duration;

use sqlx::{
    PgConnection, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions, PgSslMode},
};

use crate::database::now_ms;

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
    /// An authentication query failed.
    Query(String),
}

impl std::fmt::Display for PgError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connect(e) => write!(f, "PostgreSQL 连接失败：{e}"),
            Self::Privilege(e) => write!(f, "PostgreSQL schema 权限不足：{e}"),
            Self::Migration(e) => write!(f, "PostgreSQL 迁移失败：{e}"),
            Self::Query(e) => write!(f, "PostgreSQL 查询失败：{e}"),
        }
    }
}

impl std::error::Error for PgError {}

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

impl crate::database::PostgresDatabase {
    /// Refuse a second Server attached to the same PostgreSQL database.
    pub async fn try_advisory_lock(
        &self,
        namespace: i32,
        key: i32,
    ) -> Result<Option<InstanceLock>, PgError> {
        let mut connection = self
            .pool()
            .acquire()
            .await
            .map_err(|e| PgError::Connect(e.to_string()))?;
        let acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1, $2)")
            .bind(namespace)
            .bind(key)
            .fetch_one(&mut *connection)
            .await
            .map_err(|e| PgError::Query(e.to_string()))?;
        if !acquired {
            return Ok(None);
        }
        // A pooled connection could be reused and inadvertently keep the lock alive.
        // Detach it from the pool so dropping InstanceLock closes the session.
        Ok(Some(InstanceLock(connection.detach())))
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
            "public.sisyphus_infrastructure_probe_{}_{}",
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
}
