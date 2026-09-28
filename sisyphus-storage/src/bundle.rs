//! Server 存储组合根。SQLite 专有的池与查询由 `sqlite` 适配器持有。

use std::{future::Future, path::Path, pin::Pin, sync::Arc};

use sqlx::SqlitePool;
use sqlx::migrate::Migrator;

use crate::{
    agents::{registry::AgentRepo, upgrade_packages::UpgradePackageRepo},
    artifacts::{ArtifactMetadataRepo, deletions::DeletionRepo},
    database::StoreError,
    execution::{builds::BuildRepo, jobs::JobRepo},
    logs::{BuildLogStore, LocalLogArchiveStore, agent_log_buffers::LogBufferReport},
    maintenance::{cleanup, consistency},
    object_store::{S3BackendIdentity, S3Client, S3Config, S3IdentityRepo, StorageError},
    projects::{
        favorites::FavoriteRepo, members::MemberRepo, pipelines::PipelineRepo,
        repository::ProjectRepo, scm_credentials::ScmCredentialRepo, secrets::SecretRepo,
        triggers::TriggerRepo,
    },
    security::{
        audit::AuditRepo,
        sessions::SessionRepo,
        tokens::PatRepo,
        users::{User, UserRepo},
    },
    smtp_config::SmtpConfigRepo,
    snapshot::{RecentBuild, Snapshot},
    sqlite::adapter::SqliteAdapter,
};

/// 仓储操作的可发送异步结果。
pub type StoreFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, StoreError>> + Send + 'a>>;

/// 首次初始化的业务仓储与事务边界。
///
/// `create_first_admin` 必须在同一事务中写入初始化标记、管理员和审计事件；
/// 失败时三者全部回滚。调用方不接触连接、SQL 或后端事务类型。
pub trait SetupRepository: std::fmt::Debug + Send + Sync {
    /// 实例是否仍需首次初始化。
    fn setup_needed(&self) -> StoreFuture<'_, bool>;

    /// 原子完成首次初始化；已被其他请求完成时返回 `None`。
    fn create_first_admin<'a>(
        &'a self,
        username: &'a str,
        password_hash: &'a str,
    ) -> StoreFuture<'a, Option<User>>;
}

impl SetupRepository for UserRepo {
    fn setup_needed(&self) -> StoreFuture<'_, bool> {
        Box::pin(UserRepo::setup_needed(self))
    }

    fn create_first_admin<'a>(
        &'a self,
        username: &'a str,
        password_hash: &'a str,
    ) -> StoreFuture<'a, Option<User>> {
        Box::pin(UserRepo::create_first_admin(self, username, password_hash))
    }
}

/// 一组来自同一后端的存储能力。旧 SQLite 仓储随迁移逐步收进业务接口。
#[derive(Debug, Clone)]
pub struct StoreBundle {
    sqlite: SqliteAdapter,
    /// 首次初始化的后端中立仓储与事务能力。
    pub setup: Arc<dyn SetupRepository>,
    /// 构建仓储的过渡入口。
    pub builds: BuildRepo,
    /// 任务仓储的过渡入口。
    pub jobs: JobRepo,
    /// Pipeline 仓储的过渡入口。
    pub pipelines: PipelineRepo,
    /// 项目仓储的过渡入口。
    pub projects: ProjectRepo,
    /// 机密仓储的过渡入口。
    pub secrets: SecretRepo,
    /// 用户仓储的过渡入口。
    pub users: UserRepo,
    /// 会话仓储的过渡入口。
    pub sessions: SessionRepo,
    /// 个人访问令牌仓储的过渡入口。
    pub pats: PatRepo,
    /// 收藏仓储的过渡入口。
    pub favorites: FavoriteRepo,
    /// 成员仓储的过渡入口。
    pub members: MemberRepo,
    /// SCM 凭据仓储的过渡入口。
    pub scm_credentials: ScmCredentialRepo,
    /// SMTP 配置仓储的过渡入口。
    pub smtp_config: SmtpConfigRepo,
    /// Agent 仓储的过渡入口。
    pub agents: AgentRepo,
    /// 触发器仓储的过渡入口。
    pub triggers: TriggerRepo,
    /// 审计仓储的过渡入口。
    pub audit: AuditRepo,
    /// 删除任务仓储的过渡入口。
    pub deletions: DeletionRepo,
    /// 升级包元数据仓储的过渡入口。
    pub upgrade_packages: UpgradePackageRepo,
    /// S3 后端身份记录。
    pub s3_identity: S3IdentityRepo,
}

impl StoreBundle {
    /// 打开并迁移 SQLite，然后用同一连接池装配全部能力。
    pub async fn open_sqlite_with_migrations(
        data_dir: &Path,
        migrations: &Migrator,
    ) -> Result<Self, StoreError> {
        Ok(Self::from_sqlite_adapter(
            SqliteAdapter::open(data_dir, migrations).await?,
        ))
    }

    #[cfg(test)]
    pub(crate) async fn open_sqlite(data_dir: &Path) -> Result<Self, StoreError> {
        Self::open_sqlite_with_migrations(data_dir, crate::test_support::sqlite_migrations()).await
    }

    /// 已开池调用方的兼容装配入口；生产启动应使用 [`Self::open_sqlite`]。
    pub fn from_sqlite_pool(pool: SqlitePool) -> Self {
        Self::from_sqlite_adapter(SqliteAdapter::from_pool(pool))
    }

    fn from_sqlite_adapter(sqlite: SqliteAdapter) -> Self {
        let pool = sqlite.pool().clone();
        let users = UserRepo::new(pool.clone());
        Self {
            setup: Arc::new(users.clone()),
            builds: BuildRepo::new(pool.clone()),
            jobs: JobRepo::new(pool.clone()),
            pipelines: PipelineRepo::new(pool.clone()),
            projects: ProjectRepo::new(pool.clone()),
            secrets: SecretRepo::new(pool.clone()),
            users,
            sessions: SessionRepo::new(pool.clone()),
            pats: PatRepo::new(pool.clone()),
            favorites: FavoriteRepo::new(pool.clone()),
            members: MemberRepo::new(pool.clone()),
            scm_credentials: ScmCredentialRepo::new(pool.clone()),
            smtp_config: SmtpConfigRepo::new(pool.clone()),
            agents: AgentRepo::new(pool.clone()),
            triggers: TriggerRepo::new(pool.clone()),
            audit: AuditRepo::new(pool.clone()),
            deletions: DeletionRepo::new(pool.clone()),
            upgrade_packages: UpgradePackageRepo::new(pool.clone()),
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
    pub async fn snapshot(&self) -> Result<Snapshot, StoreError> {
        self.sqlite.snapshot().await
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

    /// 尚未迁移的 API 和测试代码使用的 SQLite 兼容入口。
    pub fn sqlite_pool_compat(&self) -> &SqlitePool {
        self.sqlite.pool()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn open_sqlite_upgrades_existing_installation_and_preserves_users() {
        let temp_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../.test-temp");
        std::fs::create_dir_all(&temp_root).expect("test temp root");
        let dir = tempfile::Builder::new()
            .tempdir_in(&temp_root)
            .expect("data directory");
        crate::test_support::prepare_layout(dir.path()).expect("data layout");

        let stores = StoreBundle::open_sqlite(dir.path())
            .await
            .expect("first open");
        stores
            .users
            .create("existing-admin", "stored-hash", true)
            .await
            .expect("existing user");
        drop(stores);

        // 现有库停在 0031，升级时仅应用 0032。保留用户行作为迁移真实输入。
        let pool = crate::sqlite::bootstrap(dir.path())
            .await
            .expect("open existing db");
        sqlx::query("DROP TABLE instance_setup")
            .execute(&pool)
            .await
            .expect("remove new schema");
        sqlx::query("DELETE FROM _sqlx_migrations WHERE version = 32")
            .execute(&pool)
            .await
            .expect("restore old version");
        pool.close().await;

        let upgraded = StoreBundle::open_sqlite(dir.path()).await.expect("upgrade");
        assert!(!upgraded.setup.setup_needed().await.expect("setup state"));
        assert!(
            upgraded
                .users
                .get_by_username("existing-admin")
                .await
                .expect("lookup")
                .is_some()
        );
        drop(upgraded);

        let reopened = StoreBundle::open_sqlite(dir.path())
            .await
            .expect("repeat upgrade");
        assert!(!reopened.setup.setup_needed().await.expect("setup state"));
        assert!(
            reopened
                .users
                .get_by_username("existing-admin")
                .await
                .expect("lookup")
                .is_some()
        );
    }

    #[tokio::test]
    async fn setup_contract_rolls_back_failed_claim_and_survives_reopen() {
        let temp_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../.test-temp");
        std::fs::create_dir_all(&temp_root).expect("test temp root");
        let dir = tempfile::Builder::new()
            .tempdir_in(&temp_root)
            .expect("data directory");
        crate::test_support::prepare_layout(dir.path()).expect("data layout");

        let stores = StoreBundle::open_sqlite(dir.path()).await.expect("open");
        assert!(stores.setup.setup_needed().await.expect("setup state"));
        stores
            .users
            .create("taken", "existing-hash", false)
            .await
            .expect("existing user");

        assert!(
            stores
                .setup
                .create_first_admin("taken", "new-hash")
                .await
                .is_err()
        );
        assert!(stores.setup.setup_needed().await.expect("rolled back"));
        let admin = stores
            .setup
            .create_first_admin("owner", "admin-hash")
            .await
            .expect("setup transaction")
            .expect("first claim");
        assert!(admin.is_admin);
        assert!(
            stores
                .setup
                .create_first_admin("other", "unused-hash")
                .await
                .expect("second claim")
                .is_none()
        );
        drop(stores);

        let reopened = StoreBundle::open_sqlite(dir.path()).await.expect("reopen");
        assert!(
            !reopened
                .setup
                .setup_needed()
                .await
                .expect("persistent state")
        );
        assert!(
            reopened
                .users
                .get_by_username("owner")
                .await
                .expect("owner lookup")
                .is_some()
        );
        assert!(
            reopened
                .users
                .get_by_username("other")
                .await
                .expect("loser lookup")
                .is_none()
        );
    }
}
