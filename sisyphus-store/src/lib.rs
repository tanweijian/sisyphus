//! Business repositories, object publication and migration composition.

/// Artifact metadata and publication coordination.
pub mod artifacts;
mod sqlite_store;
pub use sqlite_store::SqliteStore;
pub mod database;
pub mod instance_settings;
/// Log event format, chunk repositories and archive state.
pub mod logs;
/// Business retention and consistency operations.
pub mod maintenance;
mod models;
mod object_lock;
/// Object identity and business key rules.
pub mod object_store;
mod postgres_error;
/// PostgreSQL object repository construction.
mod postgres_objects;
pub mod snapshot;

/// Build and Job business repositories.
pub mod execution;
/// PostgreSQL project and administration repositories.
pub mod postgres;
#[path = "postgres/execution/mod.rs"]
/// PostgreSQL execution repositories with persistence-owned SQL.
pub mod postgres_execution;
pub mod projects;
/// Global SMTP settings persistence.
pub mod smtp_config;
/// Backend-specific SQLite business repository namespace.
pub mod sqlite;
/// Cron and SCM poll trigger repository.
pub mod triggers;

use std::path::Path;

use database::StoreError;
use postgres::PgError;
use sisyphus_storage::{
    database::PostgresDatabase,
    postgres::{Connection, InstanceLock},
};
use sqlx::migrate::Migrator;

pub mod security;
/// Agent business repositories and their stable row models.
pub mod agents {
    mod models;
    pub mod postgres;
    pub mod sqlite;
    mod upgrade_package_models;
    pub mod upgrade_packages;
    pub use models::{
        AgentDiskUsage, AgentRow, AgentVersion, NewAgent, PendingUpgrade, VolumeUsage,
    };
    pub use sqlite::AgentRepo;
    pub use upgrade_packages::UpgradePackageRepo;
    pub use upgrade_packages::{TargetArch, TargetOs, UpgradePackageMeta};
}

/// SQLite 业务迁移集合；迁移文件沿用已发布的版本与内容。
pub static SQLITE_MIGRATIONS: Migrator = sqlx::migrate!("./src/sqlite/migrations");
/// PostgreSQL 业务迁移集合；迁移文件沿用已发布的版本与内容。
pub static POSTGRES_MIGRATIONS: Migrator = sqlx::migrate!("./src/postgres/migrations");

/// PostgreSQL business composition root.
#[derive(Debug, Clone)]
pub struct PostgresStore {
    database: PostgresDatabase,
    execution: execution::PostgresExecutionStore,
    triggers: triggers::PostgresTriggerRepo,
    auth: security::postgres_auth::PostgresAuth,
}

impl PostgresStore {
    /// Typed instance settings for this database.
    pub fn instance_settings(&self) -> instance_settings::InstanceSettingsRepo {
        instance_settings::InstanceSettingsRepo::postgres(self.database.pool().clone())
    }
    /// Confirm an archive loss and write its audit event atomically.
    pub async fn mark_log_archive_lost(
        &self,
        job: i64,
        attempt: i32,
        reason: &str,
        actor: &str,
    ) -> Result<(), StoreError> {
        security::log_archive::postgres_mark_lost(self.database.pool(), job, attempt, reason, actor)
            .await
    }

    /// Agent registration and upgrade metadata for this installation.
    pub fn agents(&self) -> agents::postgres::AgentRepo {
        agents::postgres::AgentRepo::new(self.database.pool().clone())
    }

    /// Coordinate upgrade metadata with the object adapter supplied by Server.
    pub fn upgrade_package_store<S: sisyphus_storage::object_store::ObjectStore>(
        &self,
        objects: S,
    ) -> agents::upgrade_packages::UpgradePackageStore<S> {
        agents::upgrade_packages::UpgradePackageStore::postgres(self.agents(), objects)
    }

    /// PostgreSQL build/job repository with dialect-specific SQL and locking.
    pub fn execution(&self) -> execution::PostgresExecutionStore {
        self.execution.clone()
    }

    /// PostgreSQL trigger repository with the same row and state contract as
    /// the SQLite trigger repository.
    pub fn triggers(&self) -> triggers::PostgresTriggerRepo {
        self.triggers.clone()
    }

    /// Run one PostgreSQL retention pass through the persistence composition root.
    pub async fn sweep_cleanup(
        &self,
        artifacts_root: &Path,
        now: i64,
        retention_days: i64,
        log_retention_days: i64,
        s3: Option<&sisyphus_storage::object_store::S3Client>,
    ) -> Result<maintenance::postgres_cleanup::CleanupReport, StoreError> {
        maintenance::postgres_cleanup::sweep_with_log_retention(
            self.database.pool(),
            artifacts_root,
            now,
            retention_days,
            log_retention_days,
            s3,
        )
        .await
    }

    /// Connect to the configured PostgreSQL database and apply business migrations.
    pub async fn open(
        connection: &Connection,
        identity_path: &Path,
        completed: bool,
    ) -> Result<Self, PgError> {
        Self::from_database(
            PostgresDatabase::connect(connection).await?,
            identity_path,
            completed,
        )
        .await
    }

    /// Validate installation identity and apply business migrations to a typed database.
    pub async fn from_database(
        database: PostgresDatabase,
        identity_path: &Path,
        completed: bool,
    ) -> Result<Self, PgError> {
        let pool = database.pool();
        let identity_table: Option<String> =
            sqlx::query_scalar("SELECT to_regclass('public.instance_identity')::text")
                .fetch_one(pool)
                .await
                .map_err(|error| PgError::Query(error.to_string()))?;
        if completed && identity_table.is_none() {
            return Err(PgError::Identity("已初始化实例不能连接空数据库".into()));
        }
        if identity_table.is_some() {
            let database_id: Option<String> = sqlx::query_scalar(
                "SELECT installation_id FROM public.instance_identity WHERE id = 1",
            )
            .fetch_optional(pool)
            .await
            .map_err(|error| PgError::Query(error.to_string()))?;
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
        database.migrate(&POSTGRES_MIGRATIONS).await?;

        let auth = security::postgres_auth::PostgresAuth::new(database.pool().clone());
        let database_id: Option<String> =
            sqlx::query_scalar("SELECT installation_id FROM instance_identity WHERE id = 1")
                .fetch_optional(database.pool())
                .await
                .map_err(|error| PgError::Query(error.to_string()))?;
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
            (Some(local), Some(database)) if local == database => {}
            (None, None) => {}
            (Some(_), None) if !completed && auth.setup_needed().await? => {}
            _ => {
                return Err(PgError::Identity(
                    "本地 data dir 与目标数据库不是同一安装".into(),
                ));
            }
        }
        let execution = execution::PostgresExecutionStore::new(database.pool().clone());
        let triggers = triggers::PostgresTriggerRepo::new(database.pool().clone());
        Ok(Self {
            database,
            execution,
            triggers,
            auth,
        })
    }

    /// Lock the database before identity validation or business migrations.
    /// Server keeps this dedicated session across preparation and activation.
    pub async fn from_database_with_lock(
        database: PostgresDatabase,
        identity_path: &Path,
        completed: bool,
    ) -> Result<(Self, InstanceLock), PgError> {
        let lock = Self::lock_database(&database).await?;
        let store = Self::from_database(database, identity_path, completed).await?;
        Ok((store, lock))
    }

    /// Whether this installation still needs its first administrator.
    pub async fn setup_needed(&self) -> Result<bool, PgError> {
        self.auth.setup_needed().await
    }

    /// Hold the single Server advisory lock for this installation.
    pub async fn acquire_instance_lock(&self) -> Result<InstanceLock, PgError> {
        Self::lock_database(&self.database).await
    }

    async fn lock_database(database: &PostgresDatabase) -> Result<InstanceLock, PgError> {
        database
            .try_advisory_lock(1936287078, 1)
            .await?
            .ok_or_else(|| PgError::Identity("另一个 Server 已占用该 PostgreSQL 数据库".into()))
    }

    /// Persist the installation identity as soon as database preparation succeeds.
    pub async fn bind_installation(&self, installation_id: &str) -> Result<(), PgError> {
        self.auth.bind_installation(installation_id).await
    }

    /// Include initial runtime policy in the first-administrator transaction.
    pub async fn create_first_admin_with_policy(
        &self,
        username: &str,
        hash: &str,
        installation_id: &str,
        runtime: crate::instance_settings::RuntimePolicy,
    ) -> Result<bool, PgError> {
        self.auth
            .create_first_admin_with_policy(username, hash, installation_id, Some(runtime))
            .await
    }

    /// Complete Setup with both initial settings groups in one transaction.
    pub async fn create_first_admin_with_settings(
        &self,
        username: &str,
        hash: &str,
        installation_id: &str,
        runtime: crate::instance_settings::RuntimePolicy,
        storage: &crate::instance_settings::BuildStorageSettings,
    ) -> Result<bool, PgError> {
        self.auth
            .create_first_admin_with_settings(
                username,
                hash,
                installation_id,
                Some(runtime),
                Some(storage),
            )
            .await
    }

    /// Atomically create the first administrator and bind this installation ID.
    pub async fn create_first_admin(
        &self,
        username: &str,
        password_hash: &str,
        installation_id: &str,
    ) -> Result<bool, PgError> {
        self.auth
            .create_first_admin(username, password_hash, installation_id)
            .await
    }
}

impl PostgresStore {
    /// Complete Setup with its validated storage settings atomically.
    pub async fn create_first_admin_with_storage(
        &self,
        username: &str,
        password_hash: &str,
        installation_id: &str,
        storage: &crate::instance_settings::BuildStorageSettings,
    ) -> Result<bool, PgError> {
        self.auth
            .create_first_admin_with_storage(
                username,
                password_hash,
                installation_id,
                Some(storage),
            )
            .await
    }

    /// Authentication operations on this installation.
    pub fn auth(&self) -> security::postgres_auth::PostgresAuth {
        self.auth.clone()
    }
    /// Identity and audit operations on this installation.
    pub fn identity(&self) -> security::postgres_identity::PostgresIdentity {
        security::postgres_identity::PostgresIdentity::new(self.database.pool().clone())
    }
    /// Live log chunks on this installation.
    pub fn log_chunks(&self) -> logs::postgres::ChunkRepository {
        logs::postgres::ChunkRepository::new(self.database.pool().clone())
    }
    /// Terminal archives use the local directory selected by Server.
    pub fn log_archives(
        &self,
        data_dir: &Path,
    ) -> logs::postgres::log_archives::LocalLogArchiveStore {
        logs::postgres::log_archives::LocalLogArchiveStore::new(
            self.database.pool().clone(),
            data_dir.join("log-archives"),
        )
    }
    /// Driver pool for backend contracts and persistence adapters.
    pub fn pool(&self) -> &sqlx::PgPool {
        self.database.pool()
    }
    /// Verify generic database connectivity and DDL privileges.
    pub async fn probe(connection: &Connection) -> Result<(), PgError> {
        PostgresDatabase::probe(connection)
            .await
            .map_err(Into::into)
    }
}

#[cfg(test)]
mod test_support {
    pub fn tempdir() -> std::io::Result<crate::test_tempdir::TempDir> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/.test-temp");
        std::fs::create_dir_all(&root)?;
        crate::test_tempdir::tempdir_in(root)
    }

    pub fn prepare_layout(root: &std::path::Path) -> std::io::Result<()> {
        for sub in ["artifacts", "upgrade-packages", "backups"] {
            std::fs::create_dir_all(root.join(sub))?;
        }
        Ok(())
    }

    pub async fn bootstrap(root: &std::path::Path) -> Result<sqlx::SqlitePool, super::StoreError> {
        Ok(
            sisyphus_storage::sqlite::bootstrap_with_migrations(root, &super::SQLITE_MIGRATIONS)
                .await?,
        )
    }
}

#[cfg(test)]
#[path = "../tests/common/tempdir.rs"]
pub(crate) mod test_tempdir;

#[cfg(test)]
mod tests {
    use super::*;

    trait SetupContract {
        type Error: std::fmt::Debug;
        async fn setup_needed(&self) -> Result<bool, Self::Error>;
        async fn create_first_admin(&self, username: &str, hash: &str)
        -> Result<bool, Self::Error>;
    }

    impl SetupContract for SqliteStore {
        type Error = StoreError;

        async fn setup_needed(&self) -> Result<bool, Self::Error> {
            self.setup_needed().await
        }

        async fn create_first_admin(
            &self,
            username: &str,
            hash: &str,
        ) -> Result<bool, Self::Error> {
            self.create_first_admin(username, hash).await
        }
    }

    struct PostgresSetup {
        persistence: PostgresStore,
        installation_id: String,
    }

    impl SetupContract for PostgresSetup {
        type Error = PgError;

        async fn setup_needed(&self) -> Result<bool, Self::Error> {
            self.persistence.setup_needed().await
        }

        async fn create_first_admin(
            &self,
            username: &str,
            hash: &str,
        ) -> Result<bool, Self::Error> {
            self.persistence
                .create_first_admin(username, hash, &self.installation_id)
                .await
        }
    }

    async fn assert_setup_contract<T: SetupContract>(setup: &T) {
        assert!(setup.setup_needed().await.expect("initial setup"));
        assert!(
            setup
                .create_first_admin("owner", "stored-hash")
                .await
                .expect("first claim")
        );
        assert!(
            !setup
                .create_first_admin("second", "unused-hash")
                .await
                .expect("second claim")
        );
        assert!(!setup.setup_needed().await.expect("completed setup"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sqlite_setup_claim_survives_reopen() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
        let dir = crate::test_tempdir::tempdir_in(root).expect("data dir");
        let persistence = crate::SqliteStore::open(dir.path()).await.expect("open");
        assert_setup_contract(&persistence).await;
        drop(persistence);
        let reopened = crate::SqliteStore::open(dir.path()).await.expect("reopen");
        assert!(!reopened.setup_needed().await.expect("completed setup"));
    }

    /// CI supplies a real, isolated PostgreSQL database for this contract.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires SISYPHUS_TEST_POSTGRES_* connection fields"]
    async fn postgres_setup_claim_survives_reopen() {
        let host = std::env::var("SISYPHUS_TEST_POSTGRES_HOST").expect("host");
        let port = std::env::var("SISYPHUS_TEST_POSTGRES_PORT")
            .expect("port")
            .parse()
            .expect("numeric port");
        let connection = Connection {
            host,
            port,
            database: std::env::var("SISYPHUS_TEST_POSTGRES_DATABASE").expect("database"),
            username: std::env::var("SISYPHUS_TEST_POSTGRES_USERNAME").expect("username"),
            password: std::env::var("SISYPHUS_TEST_POSTGRES_PASSWORD").expect("password"),
            verify_tls: std::env::var("SISYPHUS_TEST_POSTGRES_TLS")
                .is_ok_and(|mode| mode == "verify-full"),
            ca_path: None,
        };
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
        let dir = crate::test_tempdir::tempdir_in(root).expect("data dir");
        let identity = dir.path().join("installation.id");
        let installation_id = "persistence-setup-contract";
        std::fs::write(&identity, installation_id).expect("local installation identity");
        let setup = PostgresSetup {
            persistence: PostgresStore::open(&connection, &identity, false)
                .await
                .expect("open"),
            installation_id: installation_id.into(),
        };
        assert_setup_contract(&setup).await;
        drop(setup);
        let reopened = PostgresStore::open(&connection, &identity, true)
            .await
            .expect("reopen");
        assert!(!reopened.setup_needed().await.expect("completed setup"));
    }
}
