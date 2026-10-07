use crate::{agents, projects, security, sqlite};
// SQLite business composition root.

use std::{path::Path, sync::Arc};

use sisyphus_storage::database::SqliteDatabase;
use sqlx::SqlitePool;

use crate::artifacts::ArtifactMetadataRepo;
use crate::artifacts::deletions::DeletionRepo;
use crate::database::StoreError;
use crate::execution::builds::BuildRepo;
use crate::execution::jobs::JobRepo;
use crate::logs::BuildLogStore;
use crate::logs::LocalLogArchiveStore;
use crate::logs::agent_log_buffers::LogBufferReport;
use crate::maintenance::cleanup;
use crate::maintenance::consistency;
use crate::object_store::S3BackendIdentity;
use crate::object_store::S3Client;
use crate::object_store::S3Config;
use crate::object_store::S3IdentityRepo;
use crate::object_store::StorageError;
use crate::projects::favorites::FavoriteRepo;
use crate::projects::members::MemberRepo;
use crate::projects::pipelines::PipelineRepo;
use crate::projects::repository::ProjectRepo;
use crate::projects::scm_credentials::ScmCredentialRepo;
use crate::projects::secrets::SecretRepo;
use crate::projects::triggers::TriggerRepo;
use crate::snapshot::RecentBuild;
use crate::snapshot::Snapshot;
use crate::sqlite::adapter::SqliteAdapter;

/// 一组来自同一后端的存储能力。业务仓储由本层装配。
#[derive(Debug, Clone)]
pub struct SqliteStore {
    sqlite: SqliteAdapter,
    users: crate::security::users::UserRepo,
    sessions: crate::security::sessions::SessionRepo,
    pats: crate::security::tokens::PatRepo,
    audit: crate::security::audit::AuditRepo,
    /// 构建仓储的业务接口。
    builds: BuildRepo,
    /// 任务仓储的业务接口。
    jobs: JobRepo,
    /// Pipeline 仓储的业务接口。
    pipelines: PipelineRepo,
    /// 项目仓储的业务接口。
    projects: ProjectRepo,
    /// 机密仓储的业务接口。
    secrets: SecretRepo,
    /// 收藏仓储的业务接口。
    favorites: FavoriteRepo,
    /// 成员仓储的业务接口。
    members: MemberRepo,
    /// SCM 凭据仓储的业务接口。
    scm_credentials: ScmCredentialRepo,
    /// 触发器仓储的业务接口。
    triggers: TriggerRepo,
    /// 删除任务仓储的业务接口。
    deletions: DeletionRepo,
    /// S3 后端身份记录。
    s3_identity: S3IdentityRepo,
}

impl SqliteStore {
    /// Typed instance settings for this database.
    pub fn instance_settings(&self) -> crate::instance_settings::InstanceSettingsRepo {
        crate::instance_settings::InstanceSettingsRepo::sqlite(self.pool().clone())
    }
    /// 打开并迁移 SQLite，然后用同一连接池装配全部能力。
    pub async fn open(data_dir: &Path) -> Result<Self, StoreError> {
        Ok(Self::from_database(
            SqliteDatabase::open(data_dir, &crate::SQLITE_MIGRATIONS).await?,
        ))
    }

    /// Consume a typed infrastructure database and compose business repositories.
    pub fn from_database(database: SqliteDatabase) -> Self {
        Self::from_sqlite_adapter(SqliteAdapter::from_pool(database.into_pool()))
    }

    fn from_sqlite_adapter(sqlite: SqliteAdapter) -> Self {
        let pool = sqlite.pool().clone();
        Self {
            users: crate::security::users::UserRepo::new(pool.clone()),
            sessions: crate::security::sessions::SessionRepo::new(pool.clone()),
            pats: crate::security::tokens::PatRepo::new(pool.clone()),
            audit: crate::security::audit::AuditRepo::new(pool.clone()),
            builds: BuildRepo::new(pool.clone()),
            jobs: JobRepo::new(pool.clone()),
            pipelines: PipelineRepo::new(pool.clone()),
            projects: ProjectRepo::new(pool.clone()),
            secrets: SecretRepo::new(pool.clone()),
            favorites: FavoriteRepo::new(pool.clone()),
            members: MemberRepo::new(pool.clone()),
            scm_credentials: ScmCredentialRepo::new(pool.clone()),
            triggers: TriggerRepo::new(pool.clone()),
            deletions: DeletionRepo::new(pool.clone()),
            s3_identity: S3IdentityRepo::new(pool.clone()),
            sqlite,
        }
    }

    /// Agent 最后一次上报的日志缓冲状态。
    pub async fn latest_agent_log_buffer(
        &self,
        agent_id: i64,
    ) -> Result<Option<LogBufferReport>, StoreError> {
        self.sqlite.latest_agent_log_buffer(agent_id).await
    }

    /// 保存 Agent 最近一次日志缓冲报告。
    pub async fn report_agent_log_buffer(
        &self,
        agent_id: i64,
        report: &LogBufferReport,
    ) -> Result<(), StoreError> {
        self.sqlite.report_agent_log_buffer(agent_id, report).await
    }

    /// 概览和指标共同使用的当前业务快照。
    pub async fn snapshot(
        &self,
        agents: crate::snapshot::AgentStats,
    ) -> Result<Snapshot, StoreError> {
        self.sqlite.snapshot(agents).await
    }

    /// 在可见项目内列出最近活动的构建。
    pub async fn recent_builds(
        &self,
        visible: &[crate::projects::repository::Project],
        limit: usize,
    ) -> Result<Vec<RecentBuild>, StoreError> {
        self.sqlite.recent_builds(visible, limit).await
    }

    /// 任务所属项目是否仍可写入。
    pub async fn build_project_active(&self, build_id: i64) -> Result<bool, StoreError> {
        self.sqlite.build_project_active(build_id).await
    }

    /// 校验新 S3 配置与已持久化对象引用的身份相容。
    pub async fn s3_identity_conflicts(
        &self,
        identity: &S3BackendIdentity,
    ) -> Result<bool, StoreError> {
        Ok(self
            .s3_identity
            .get()
            .await?
            .is_some_and(|recorded| recorded != *identity)
            && self.s3_identity.has_object_refs().await?)
    }

    /// 管理员检查关系数据与对象正文是否一致。
    pub async fn check_consistency(
        &self,
        artifacts_root: &Path,
        s3: Option<&S3Client>,
        deep_hash: bool,
    ) -> Result<consistency::ConsistencyReport, StoreError> {
        self.sqlite
            .check_consistency(artifacts_root, s3, deep_hash)
            .await
    }

    /// 裁剪终态构建的数据，保留构建历史。
    pub async fn delete_build_data(
        &self,
        artifacts_root: &Path,
        build_id: i64,
        s3: Option<&S3Client>,
    ) -> Result<cleanup::CleanupReport, StoreError> {
        self.sqlite
            .delete_build_data(artifacts_root, build_id, s3)
            .await
    }

    /// 删除已标记为永久丢失的日志归档正文。
    pub async fn cleanup_lost_archives(&self, s3: Option<&S3Client>) -> Result<(), StoreError> {
        self.sqlite.cleanup_lost_archives(s3).await
    }

    /// 启动可选 S3 并检查与已持久化对象身份相容。
    pub async fn prepare_s3(
        &self,
        config: Option<&S3Config>,
    ) -> Result<Option<S3Client>, StorageError> {
        crate::object_store::prepare_s3_with_identity(&self.s3_identity, config).await
    }

    /// 后台定期清理过期构建数据与日志归档。
    pub async fn run_daily_cleanup(
        &self,
        artifacts_root: std::path::PathBuf,
        retention_days: i64,
        log_retention_days: i64,
        s3: Option<Arc<S3Client>>,
    ) {
        self.sqlite
            .run_daily_cleanup(artifacts_root, retention_days, log_retention_days, s3)
            .await;
    }

    /// 装配共享同一后端的旧日志存储与终态归档。
    pub async fn open_log_stores(
        &self,
        data_dir: &Path,
    ) -> Result<(BuildLogStore, LocalLogArchiveStore), StoreError> {
        self.sqlite.open_log_stores(data_dir).await
    }

    /// 装配沿用当前保留策略的产物元数据能力。
    pub fn artifact_metadata(&self, retention_days: i64) -> ArtifactMetadataRepo {
        self.sqlite.artifact_metadata(retention_days)
    }

    /// Driver pool for persistence contracts and backend adapters.
    pub fn pool(&self) -> &SqlitePool {
        self.sqlite.pool()
    }
    /// Users and atomic Setup operations.
    pub fn users(&self) -> security::users::UserRepo {
        self.users.clone()
    }
    /// Session lookup and invalidation.
    pub fn sessions(&self) -> security::sessions::SessionRepo {
        self.sessions.clone()
    }
    /// Personal access token operations.
    pub fn pats(&self) -> security::tokens::PatRepo {
        self.pats.clone()
    }
    /// Security audit entries.
    pub fn audit(&self) -> security::audit::AuditRepo {
        self.audit.clone()
    }
    /// Mark archive loss and record the audit atomically.
    pub async fn mark_log_archive_lost(
        &self,
        job: i64,
        attempt: i32,
        reason: &str,
        actor: &str,
    ) -> Result<(), StoreError> {
        security::log_archive::sqlite_mark_lost(self.pool(), job, attempt, reason, actor).await
    }
    /// Whether this installation needs its first administrator.
    pub async fn setup_needed(&self) -> Result<bool, StoreError> {
        self.users.setup_needed().await
    }
    /// Atomically claim Setup with the first administrator.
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
    /// Atomically persist initial runtime policy with the first administrator.
    pub async fn create_first_admin_with_policy(
        &self,
        username: &str,
        password_hash: &str,
        runtime: crate::instance_settings::RuntimePolicy,
    ) -> Result<bool, StoreError> {
        Ok(self
            .users
            .create_first_admin_with_policy(username, password_hash, Some(runtime))
            .await?
            .is_some())
    }
    /// Complete Setup with its validated, encrypted storage group atomically.
    pub async fn create_first_admin_with_storage(
        &self,
        username: &str,
        password_hash: &str,
        storage: &crate::instance_settings::BuildStorageSettings,
    ) -> Result<bool, StoreError> {
        Ok(self
            .users
            .create_first_admin_with_storage(username, password_hash, Some(storage))
            .await?
            .is_some())
    }

    /// Complete Setup with both initial settings groups in one transaction.
    pub async fn create_first_admin_with_settings(
        &self,
        username: &str,
        password_hash: &str,
        runtime: crate::instance_settings::RuntimePolicy,
        storage: &crate::instance_settings::BuildStorageSettings,
    ) -> Result<bool, StoreError> {
        Ok(self
            .users
            .create_first_admin_with_settings(username, password_hash, Some(runtime), Some(storage))
            .await?
            .is_some())
    }

    /// Agent registration and dispatch eligibility.
    pub fn agents(&self) -> agents::AgentRepo {
        agents::AgentRepo::new(self.pool().clone())
    }
    /// Agent upgrade package metadata.
    pub fn upgrade_packages(&self) -> agents::UpgradePackageRepo {
        agents::UpgradePackageRepo::new(self.pool().clone())
    }
    /// Coordinate upgrade metadata and caller-supplied object storage.
    pub fn upgrade_package_store<S: sisyphus_storage::object_store::ObjectStore>(
        &self,
        objects: S,
    ) -> agents::upgrade_packages::UpgradePackageStore<S> {
        agents::upgrade_packages::UpgradePackageStore::sqlite(self.upgrade_packages(), objects)
    }
    /// Build state and history repository.
    pub fn builds(&self) -> sqlite::execution::builds::BuildRepo {
        self.builds.clone()
    }
    /// Job state and attempts repository.
    pub fn jobs(&self) -> sqlite::execution::jobs::JobRepo {
        self.jobs.clone()
    }
    /// Cron and SCM poll trigger repository.
    pub fn triggers(&self) -> sqlite::projects::triggers::TriggerRepo {
        self.triggers.clone()
    }
    /// Project metadata repository.
    pub fn projects(&self) -> projects::repository::ProjectRepo {
        self.projects.clone()
    }
    /// Pipeline definitions and revision history.
    pub fn pipelines(&self) -> projects::pipelines::PipelineRepo {
        self.pipelines.clone()
    }
    /// Opaque project secret ciphertexts.
    pub fn secrets(&self) -> projects::secrets::SecretRepo {
        self.secrets.clone()
    }
    /// Repository composed on this database.
    pub fn favorites(&self) -> crate::projects::favorites::FavoriteRepo {
        self.favorites.clone()
    }
    /// Repository composed on this database.
    pub fn members(&self) -> crate::projects::members::MemberRepo {
        self.members.clone()
    }
    /// Repository composed on this database.
    pub fn scm_credentials(&self) -> crate::projects::scm_credentials::ScmCredentialRepo {
        self.scm_credentials.clone()
    }
    /// Repository composed on this database.
    pub fn s3_identity(&self) -> crate::object_store::S3IdentityRepo {
        self.s3_identity.clone()
    }
    /// Repository composed on this database.
    pub fn deletions(&self) -> crate::artifacts::deletions::DeletionRepo {
        self.deletions.clone()
    }
}

impl SqliteStore {
    /// Serialize local artifact publication with retention and deletion work.
    pub async fn lock_artifact_upload(&self, build_id: i64) -> tokio::sync::OwnedMutexGuard<()> {
        crate::object_lock::lock_object_scope(build_id).await
    }
}
