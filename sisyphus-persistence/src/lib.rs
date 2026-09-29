//! Business repositories, object publication and migration composition.

/// Artifact metadata and publication coordination.
pub mod artifacts;
/// Transitional SQLite business composition root.
pub mod bundle;
/// Transitional PostgreSQL repositories awaiting their domain migrations.
pub mod legacy_management;
/// Business retention and consistency operations.
pub mod maintenance;
/// Object identity and business key rules.
pub mod object_store;
/// PostgreSQL object repository construction.
pub mod postgres_objects;
use crate::postgres_objects::PostgresObjects;
use bundle::StoreBundle;
use legacy_management::ManagementStore;
pub use sisyphus_storage::{database, snapshot};
/// Log event format, chunk repositories and archive state.
pub mod logs;
use sisyphus_storage::{
    execution as legacy_execution, projects as legacy_projects, smtp_config as legacy_smtp_config,
};

/// Build and Job business repositories.
pub mod execution;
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

use sisyphus_storage::{
    database::{PostgresDatabase, SqliteDatabase, StoreError},
    postgres::{Connection, InstanceLock, PgError, PgStore},
};
use sqlx::migrate::Migrator;

pub mod security;
/// Agent business repositories and their stable row models.
pub mod agents {
    pub mod postgres;
    pub mod sqlite;
    mod upgrade_package_models;
    pub mod upgrade_packages;
    pub use sisyphus_storage::agents::registry::{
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

/// SQLite 的首个业务组合入口。其余仓储暂经旧组合根过渡。
#[derive(Debug, Clone)]
pub struct SqlitePersistence {
    stores: StoreBundle,
    builds: execution::BuildRepo,
    jobs: execution::JobRepo,
    triggers: triggers::TriggerRepo,
    users: security::users::UserRepo,
    sessions: security::sessions::SessionRepo,
    pats: security::tokens::PatRepo,
    audit: security::audit::AuditRepo,
}

impl SqlitePersistence {
    /// Open the configured SQLite file and apply the business migration set.
    pub async fn open(data_dir: &Path) -> Result<Self, StoreError> {
        let database = SqliteDatabase::open(data_dir, &SQLITE_MIGRATIONS).await?;
        let pool = database.into_pool();
        let stores = StoreBundle::from_sqlite_pool(pool);
        Ok(Self::from_legacy_bundle(stores))
    }

    /// Assemble migrated identity repositories from an existing transitional bundle.
    pub fn from_legacy_bundle(stores: StoreBundle) -> Self {
        let pool = stores.sqlite_pool_compat().clone();
        Self {
            builds: sqlite::execution::builds::BuildRepo::new(pool.clone()),
            jobs: sqlite::execution::jobs::JobRepo::new(pool.clone()),
            triggers: sqlite::projects::triggers::TriggerRepo::new(pool.clone()),
            stores,
            users: security::users::UserRepo::new(pool.clone()),
            sessions: security::sessions::SessionRepo::new(pool.clone()),
            pats: security::tokens::PatRepo::new(pool.clone()),
            audit: security::audit::AuditRepo::new(pool),
        }
    }

    /// Artifact metadata and manifest repository for this installation.
    pub fn artifact_metadata(&self, retention_days: i64) -> artifacts::ArtifactMetadataRepo {
        self.stores.artifact_metadata(retention_days)
    }

    /// Run the read-only consistency report owned by the business layer.
    pub async fn check_consistency(
        &self,
        artifacts_root: &Path,
        s3: Option<&sisyphus_storage::object_store::S3Client>,
        deep_hash: bool,
    ) -> Result<maintenance::ConsistencyReport, StoreError> {
        self.stores
            .check_consistency(artifacts_root, s3, deep_hash)
            .await
    }

    /// Remove terminal build data while preserving the build history rows.
    pub async fn delete_build_data(
        &self,
        artifacts_root: &Path,
        build_id: i64,
        s3: Option<&sisyphus_storage::object_store::S3Client>,
    ) -> Result<maintenance::CleanupReport, StoreError> {
        self.stores
            .delete_build_data(artifacts_root, build_id, s3)
            .await
    }

    /// Retry deletion of bodies for archives already marked permanently lost.
    pub async fn cleanup_lost_archives(
        &self,
        s3: Option<&sisyphus_storage::object_store::S3Client>,
    ) -> Result<(), StoreError> {
        self.stores.cleanup_lost_archives(s3).await
    }

    /// Run the configured local retention and archive cleanup loop.
    pub async fn run_daily_cleanup(
        &self,
        artifacts_root: std::path::PathBuf,
        retention_days: i64,
        log_retention_days: i64,
        s3: Option<std::sync::Arc<sisyphus_storage::object_store::S3Client>>,
    ) {
        self.stores
            .run_daily_cleanup(artifacts_root, retention_days, log_retention_days, s3)
            .await;
    }

    /// Persisted artifact and project deletion work.
    pub fn deletions(&self) -> artifacts::deletions::DeletionRepo {
        self.stores.deletions.clone()
    }
    /// User and Setup operations for this installation.
    pub fn users(&self) -> security::users::UserRepo {
        self.users.clone()
    }

    /// Session operations for this installation.
    pub fn sessions(&self) -> security::sessions::SessionRepo {
        self.sessions.clone()
    }

    /// Personal access token operations for this installation.
    pub fn pats(&self) -> security::tokens::PatRepo {
        self.pats.clone()
    }

    /// Audit operations for this installation.
    pub fn audit(&self) -> security::audit::AuditRepo {
        self.audit.clone()
    }

    /// Confirm an archive loss and write its audit event atomically.
    pub async fn mark_log_archive_lost(
        &self,
        job: i64,
        attempt: i32,
        reason: &str,
        actor: &str,
    ) -> Result<(), StoreError> {
        security::log_archive::sqlite_mark_lost(
            self.stores.sqlite_pool_compat(),
            job,
            attempt,
            reason,
            actor,
        )
        .await
    }

    /// Whether this installation still needs its first administrator.
    pub async fn setup_needed(&self) -> Result<bool, StoreError> {
        self.users.setup_needed().await
    }

    /// Atomically create the first administrator; false means Setup was already claimed.
    pub async fn create_first_admin(
        &self,
        username: &str,
        password_hash: &str,
    ) -> Result<bool, StoreError> {
        Ok(self
            .users
            .create_first_admin(username, password_hash)
            .await?
            .is_some())
    }

    /// Agent registration and heartbeat repository for this installation.
    pub fn agents(&self) -> agents::AgentRepo {
        agents::AgentRepo::new(self.stores.sqlite_pool_compat().clone())
    }

    /// Upgrade package metadata stored alongside Agent records.
    pub fn upgrade_packages(&self) -> agents::UpgradePackageRepo {
        agents::UpgradePackageRepo::new(self.stores.sqlite_pool_compat().clone())
    }

    /// Coordinate upgrade metadata with the object adapter supplied by Server.
    pub fn upgrade_package_store<S: sisyphus_storage::object_store::ObjectStore>(
        &self,
        objects: S,
    ) -> agents::upgrade_packages::UpgradePackageStore<S> {
        agents::upgrade_packages::UpgradePackageStore::sqlite(self.upgrade_packages(), objects)
    }

    /// Build repository used by Engine, Scheduler and API execution paths.
    pub fn builds(&self) -> sqlite::execution::builds::BuildRepo {
        self.builds.clone()
    }

    /// Job repository used by Engine, Scheduler and API execution paths.
    pub fn jobs(&self) -> sqlite::execution::jobs::JobRepo {
        self.jobs.clone()
    }

    /// Trigger repository used by REST and the cron/poll trigger engine.
    pub fn triggers(&self) -> sqlite::projects::triggers::TriggerRepo {
        self.triggers.clone()
    }

    /// Access the infrastructure pool for transitional repositories that have
    /// not yet moved into this persistence composition root.
    pub fn sqlite_pool_compat(&self) -> &sqlx::SqlitePool {
        self.stores.sqlite_pool_compat()
    }

    /// Project repository assembled inside persistence.
    pub fn projects(&self) -> projects::repository::ProjectRepo {
        projects::repository::ProjectRepo::new(self.sqlite_pool_compat().clone())
    }

    /// Pipeline repository assembled inside persistence.
    pub fn pipelines(&self) -> projects::pipelines::PipelineRepo {
        projects::pipelines::PipelineRepo::new(self.sqlite_pool_compat().clone())
    }

    /// Secret repository assembled inside persistence.
    pub fn secrets(&self) -> projects::secrets::SecretRepo {
        projects::secrets::SecretRepo::new(self.sqlite_pool_compat().clone())
    }

    /// Other business paths migrate in later tickets.
    pub fn into_legacy_bundle(self) -> StoreBundle {
        self.stores
    }
}

/// PostgreSQL 的首个业务组合入口。其余仓储暂经旧 store 过渡。
#[derive(Debug, Clone)]
pub struct PostgresPersistence {
    store: PgStore,
    execution: execution::PostgresExecutionStore,
    triggers: triggers::PostgresTriggerRepo,
    auth: security::postgres_auth::PostgresAuth,
}

impl PostgresPersistence {
    /// Assemble execution repositories from the transitional PostgreSQL store.
    pub fn execution_from_legacy_store(store: &PgStore) -> execution::PostgresExecutionStore {
        execution::PostgresExecutionStore::new(store.pool_for_maintenance().clone())
    }

    /// Assemble migrated live log chunks from the transitional handle.
    pub fn log_chunks_from_legacy_store(store: &PgStore) -> logs::postgres::ChunkRepository {
        logs::postgres::ChunkRepository::new(store.pool_for_maintenance().clone())
    }

    /// Assemble terminal log archives from the transitional handle.
    pub fn log_archives_from_legacy_store(
        store: &PgStore,
        data_dir: &Path,
    ) -> logs::postgres::log_archives::LocalLogArchiveStore {
        logs::postgres::log_archives::LocalLogArchiveStore::new(
            store.pool_for_maintenance().clone(),
            data_dir.join("log-archives"),
        )
    }

    /// Assemble trigger repositories from the transitional PostgreSQL store.
    pub fn triggers_from_legacy_store(store: &PgStore) -> triggers::PostgresTriggerRepo {
        triggers::PostgresTriggerRepo::new(store.pool_for_maintenance().clone())
    }

    /// Assemble migrated authentication operations while other domains still use PgStore.
    pub fn auth_from_legacy_store(store: &PgStore) -> security::postgres_auth::PostgresAuth {
        security::postgres_auth::PostgresAuth::new(store.pool_for_maintenance().clone())
    }

    /// Assemble migrated identity operations while other domains still use PgStore.
    pub fn identity_from_legacy_store(
        store: &PgStore,
    ) -> security::postgres_identity::PostgresIdentity {
        security::postgres_identity::PostgresIdentity::new(store.pool_for_maintenance().clone())
    }

    /// Assemble identity operations for a transitional management repository.
    pub fn identity_from_legacy_management(
        store: &ManagementStore,
    ) -> security::postgres_identity::PostgresIdentity {
        security::postgres_identity::PostgresIdentity::new(
            store.pool_for_business_migration().clone(),
        )
    }

    /// Confirm an archive loss and write its audit event atomically.
    pub async fn mark_log_archive_lost(
        store: &PgStore,
        job: i64,
        attempt: i32,
        reason: &str,
        actor: &str,
    ) -> Result<(), StoreError> {
        security::log_archive::postgres_mark_lost(
            store.pool_for_maintenance(),
            job,
            attempt,
            reason,
            actor,
        )
        .await
    }

    /// Agent registration and upgrade metadata for this installation.
    pub fn agents(&self) -> agents::postgres::AgentRepo {
        agents::postgres::AgentRepo::from_store(&self.store)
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

    /// Artifact metadata repository assembled inside the PostgreSQL
    /// persistence composition root.
    pub fn artifacts(&self, retention_days: i64) -> artifacts::postgres::ArtifactMetadataRepo {
        PostgresObjects::artifacts(&self.store, retention_days)
    }

    /// Persisted deletion queue assembled inside the PostgreSQL composition root.
    pub fn deletions(&self) -> artifacts::postgres_deletions::DeletionRepo {
        PostgresObjects::deletions(&self.store)
    }

    /// Read-only consistency report owned by the business persistence layer.
    pub async fn check_consistency(
        &self,
        artifacts_root: &Path,
        s3: Option<&sisyphus_storage::object_store::S3Client>,
        deep_hash: bool,
    ) -> Result<maintenance::postgres_consistency::ConsistencyReport, StoreError> {
        PostgresObjects::check_consistency(&self.store, artifacts_root, s3, deep_hash).await
    }

    /// Remove terminal build data while preserving build history rows.
    pub async fn delete_build_data(
        &self,
        artifacts_root: &Path,
        build_id: i64,
        s3: Option<&sisyphus_storage::object_store::S3Client>,
    ) -> Result<maintenance::postgres_cleanup::CleanupReport, StoreError> {
        PostgresObjects::delete_build_data(&self.store, artifacts_root, build_id, s3).await
    }

    /// Retry deletion of bodies for archives already marked permanently lost.
    pub async fn cleanup_lost_archives(
        &self,
        s3: Option<&sisyphus_storage::object_store::S3Client>,
    ) -> Result<(), StoreError> {
        PostgresObjects::cleanup_lost_archives(&self.store, s3).await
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
            self.store.pool_for_maintenance(),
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
        let database = PostgresDatabase::connect(connection).await?;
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
        let store = PgStore::from_pool(database.into_pool());
        let auth = security::postgres_auth::PostgresAuth::new(store.pool_for_maintenance().clone());
        let database_id: Option<String> =
            sqlx::query_scalar("SELECT installation_id FROM instance_identity WHERE id = 1")
                .fetch_optional(store.pool_for_maintenance())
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
        let execution =
            execution::PostgresExecutionStore::new(store.pool_for_maintenance().clone());
        let triggers = triggers::PostgresTriggerRepo::new(store.pool_for_maintenance().clone());
        Ok(Self {
            store,
            execution,
            triggers,
            auth,
        })
    }

    /// Whether this installation still needs its first administrator.
    pub async fn setup_needed(&self) -> Result<bool, PgError> {
        self.auth.setup_needed().await
    }

    /// Hold the single Server advisory lock for this installation.
    pub async fn acquire_instance_lock(&self) -> Result<InstanceLock, PgError> {
        self.store.acquire_instance_lock().await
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

    /// Other business paths migrate in later tickets.
    pub fn into_legacy_store(self) -> PgStore {
        self.store
    }
}

#[cfg(test)]
mod test_support {
    pub fn tempdir() -> std::io::Result<tempfile::TempDir> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/.test-temp");
        std::fs::create_dir_all(&root)?;
        tempfile::tempdir_in(root)
    }

    pub fn prepare_layout(root: &std::path::Path) -> std::io::Result<()> {
        for sub in ["artifacts", "upgrade-packages", "backups"] {
            std::fs::create_dir_all(root.join(sub))?;
        }
        Ok(())
    }

    pub async fn bootstrap(root: &std::path::Path) -> Result<sqlx::SqlitePool, super::StoreError> {
        sisyphus_storage::sqlite::bootstrap_with_migrations(root, &super::SQLITE_MIGRATIONS).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    trait SetupContract {
        type Error: std::fmt::Debug;
        async fn setup_needed(&self) -> Result<bool, Self::Error>;
        async fn create_first_admin(&self, username: &str, hash: &str)
        -> Result<bool, Self::Error>;
    }

    impl SetupContract for SqlitePersistence {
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
        persistence: PostgresPersistence,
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

    #[tokio::test]
    async fn sqlite_setup_claim_survives_reopen() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
        let dir = tempfile::tempdir_in(root).expect("data dir");
        let persistence = crate::SqlitePersistence::open(dir.path())
            .await
            .expect("open");
        assert_setup_contract(&persistence).await;
        drop(persistence);
        let reopened = crate::SqlitePersistence::open(dir.path())
            .await
            .expect("reopen");
        assert!(!reopened.setup_needed().await.expect("completed setup"));
    }

    /// CI supplies a real, isolated PostgreSQL database for this contract.
    #[tokio::test]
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
        let dir = tempfile::tempdir_in(root).expect("data dir");
        let identity = dir.path().join("installation.id");
        let installation_id = "persistence-setup-contract";
        std::fs::write(&identity, installation_id).expect("local installation identity");
        let setup = PostgresSetup {
            persistence: PostgresPersistence::open(&connection, &identity, false)
                .await
                .expect("open"),
            installation_id: installation_id.into(),
        };
        assert_setup_contract(&setup).await;
        drop(setup);
        let reopened = PostgresPersistence::open(&connection, &identity, true)
            .await
            .expect("reopen");
        assert!(!reopened.setup_needed().await.expect("completed setup"));
    }
}
