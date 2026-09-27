//! Server 存储组合根。SQLite 兼容入口只供尚未迁移的调用方使用。

use std::{future::Future, path::Path, pin::Pin, sync::Arc};

use sqlx::SqlitePool;

use crate::{
    agents::{registry::AgentRepo, upgrade_packages::UpgradePackageRepo},
    artifacts::deletions::DeletionRepo,
    database::{self, StoreError},
    execution::{builds::BuildRepo, jobs::JobRepo},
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
    pool: SqlitePool,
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
}

impl StoreBundle {
    /// 打开并迁移 SQLite，然后用同一连接池装配全部能力。
    pub async fn open_sqlite(data_dir: &Path) -> Result<Self, StoreError> {
        Ok(Self::from_sqlite_pool(database::bootstrap(data_dir).await?))
    }

    /// 已开池调用方的兼容装配入口；生产启动应使用 [`Self::open_sqlite`]。
    pub fn from_sqlite_pool(pool: SqlitePool) -> Self {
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
            pool,
        }
    }

    /// 尚未迁移的 API、调度和维护代码使用的 SQLite 兼容入口。
    pub fn sqlite_pool_compat(&self) -> &SqlitePool {
        &self.pool
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn setup_contract_rolls_back_failed_claim_and_survives_reopen() {
        let temp_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/test-temp");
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
