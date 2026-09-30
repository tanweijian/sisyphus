//! REST HTTP adapter（ADR-0005/0010；票 B2a-T3/T4、B2b-T1/T2/T3/T4/T5）。
//!
//! - 业务端点全部挂 `/api/v1/` 前缀，统一 JSON 错误形态（[`error`]）。
//! - `/api/v1` 受保护段全局面挂两层中间件：认证（[`auth::require_auth`]，
//!   401，票 B2b-T1/T3：cookie 会话与 Bearer PAT 双通道）在外层先跑；
//!   CSRF 防护（[`csrf::csrf_protect`]，403，票 B2b-T2）在其内层——只拦
//!   「已认证且以 cookie 认证」的非安全方法请求（Bearer 天然免疫）。
//!   授权（403/404）不做全局中间件：角色是「项目 × 用户」函数，由各端点
//!   声明 [`policy`] 的 extractor 裁决（项目域票 B2b-T5；全局 admin 域票
//!   B2b-T4；矩阵本体在 [`crate::auth`]）。放行清单仅 login、register
//!   （开关限定，票 B2b-T4）、setup（healthz 与静态资源面不在 `/api/v1`
//!   下，天然不拦）。未匹配路由不走中间件，维持 JSON 404 兜底。
//! - handler 依赖经 [`AppState`] 注入；进程级能力由 [`crate::Server`] 组合根
//!   装配，测试与二进制共用同一装配；登录限流器为进程内状态，随 [`AppState`]
//!   存活（重启即清，票 B2b-T2）；注册开关（config `[auth]
//!   registration_enabled`，默认关）随 [`AppState`] 注入 register 端点
//!   （票 B2b-T4）。
//! - `GET /healthz` 不鉴权、不查库，仅表进程存活（Docker HEALTHCHECK 探活，
//!   ADR-0010/0019）。
//! - Swagger UI 与 OpenAPI JSON 仅开发期（debug 构建）挂载。
//! - 非 `/api` 未命中路径走静态资源解析（web 模块：本地覆盖目录 → 内嵌
//!   sisyphus-web 产物 → SPA fallback 回 index.html，B2a-T5）。

pub mod agents;
pub mod artifact_repository;
pub mod artifacts;
pub mod audit;
pub mod auth;
pub mod builds;
pub mod consistency;
pub mod csrf;
pub mod deletions;
pub mod docs;
pub mod error;
pub mod favorites;
pub mod health;
pub mod log_archives;
pub mod logs;
pub mod members;
pub mod metrics;
pub mod overview;
pub mod pipelines;
pub mod policy;
pub mod projects;
pub mod s3_config;
pub mod scm;
pub mod secrets;
pub mod smtp_config;
pub mod tokens;
pub mod triggers;
pub mod upgrade_packages;
pub mod users;

pub(crate) mod web;

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::State;
use axum::http::Uri;
use axum::middleware::{from_fn, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::{Extension, Router};
use sisyphus_store::{
    SqliteStore,
    execution::{BuildRepo, JobRepo},
    triggers::TriggerRepo as PersistenceTriggerRepo,
};

pub use docs::ApiDoc;

use crate::api::error::ApiError;
use crate::application::agents::Application as AgentApplication;
use crate::application::identity::Application as IdentityApplication;
use crate::application::management::{
    Application as ManagementApplication, Error as ManagementError,
};
use crate::application::objects::Application as ObjectApplication;
use crate::application::pat::Application as PatApplication;
use crate::application::setup::Application as SetupApplication;
pub use crate::config::ArtifactTransferLimits;
use crate::config::LogArchiveBackend;
use crate::engine::Engine;
use crate::events::EventBus;
use crate::grpc::SessionRegistry;
use crate::security::MasterKey;
use crate::setup_access::SetupAccess;
use sisyphus_storage::object_store::LocalObjectStore;
use sisyphus_store::agents::sqlite::AgentRepo;
use sisyphus_store::agents::upgrade_packages::UpgradePackageStore;
use sisyphus_store::artifacts::repository::ArtifactMetadataRepo;
use sisyphus_store::artifacts::repository::LocalDiskArtifactStore;
use sisyphus_store::logs::BuildLogStore;
use sisyphus_store::logs::LocalLogArchiveStore;
use sisyphus_store::object_store::S3Client;
use sisyphus_store::projects::favorites::FavoriteRepo;
use sisyphus_store::projects::members::MemberRepo;
use sisyphus_store::projects::pipelines::PipelineRepo;
use sisyphus_store::projects::repository::ProjectRepo;
use sisyphus_store::projects::scm_credentials::ScmCredentialRepo;
use sisyphus_store::projects::secrets::SecretRepo;
use sisyphus_store::security::audit::AuditRepo;
use sisyphus_store::security::sessions::SessionRepo;
use sisyphus_store::security::tokens::PatRepo;
use sisyphus_store::security::users::UserRepo;
use sisyphus_store::smtp_config::SmtpConfigRepo;

/// REST 层共享状态：从同一存储组合根注入业务能力。
#[derive(Debug, Clone)]
pub struct AppState {
    /// Shared build-data application seam used by SQLite HTTP handlers and
    /// mirrored by the PostgreSQL runtime.
    pub(crate) object_app: ObjectApplication,
    /// Business persistence composition root.  Execution and trigger repos are
    /// obtained from here so API/Engine/Scheduler share one contract.
    pub persistence: SqliteStore,
    /// 同一后端的业务存储能力。
    /// Build repository owned by the persistence layer.
    pub builds: BuildRepo,
    /// Job repository owned by the persistence layer.
    pub jobs: JobRepo,
    /// 后端中立的初始化引导应用能力。
    pub(crate) setup_app: SetupApplication,
    /// Effective data directory, available to the Setup configuration view.
    pub data_dir: PathBuf,
    /// 项目元数据 repo。
    pub projects: ProjectRepo,
    /// pipeline 定义 repo。
    pub pipelines: PipelineRepo,
    /// 用户 repo（认证面）。
    pub users: UserRepo,
    /// 会话 repo（认证面）。
    pub sessions: SessionRepo,
    /// PAT repo（认证面 + 管理端点，票 B2b-T3）。
    pub pats: PatRepo,
    /// 后端中立的 PAT 应用能力；HTTP handler 不直接操作 PAT 仓储。
    pub(crate) pat_app: PatApplication,
    /// 后端中立的用户身份与全局管理应用能力。
    pub(crate) identity_app: IdentityApplication,
    /// 后端中立的项目管理、权限、机密与 SCM 应用能力。
    pub(crate) management_app: ManagementApplication,
    /// 后端中立的 Agent 管理、升级与通道应用能力。
    pub(crate) agent_app: AgentApplication,
    /// 当前用户的流水线收藏 repo（票 #137）。
    pub favorites: FavoriteRepo,
    /// 项目成员 repo（授权面 + 成员管理端点，票 B2b-T5）。
    pub members: MemberRepo,
    /// 项目机密 repo（票 B2b-T6：建/覆写/列名/删，值只写不读）。
    pub secrets: SecretRepo,
    /// 项目 SCM 凭据 repo（票 B5-T3，ADR-0015/0016：加密落库 + 探测路径解密；
    /// create/项目设置可存取，poll 与测试连接解密后经 ASKPASS/递送探测）。
    pub scm_credentials: ScmCredentialRepo,
    /// 全局 SMTP 配置 repo（票 B5-T5，ADR-0014/0015：单行发件配置，加密落库；
    /// notify 终态发送路径读用，REST GET 转脱敏形态）。
    pub smtp_config: SmtpConfigRepo,
    /// Agent 注册面 repo（票 B2c-T3：建条目/启停/编辑/在线维护/标签匹配；
    /// REST 面与 gRPC 通道认证面共用）。
    pub agents: AgentRepo,
    /// 触发器 repo（票 B2c-T6，ADR-0016：cron/poll 触发源 CRUD + 基线/探测
    /// 历史；REST 面 CRUD 消费，trigger 引擎后台扫表消费）。
    pub triggers: PersistenceTriggerRepo,
    /// 审计日志 repo（票 B2b-T7，ADR-0015：只增 + 过滤回放，全局 admin
    /// 查询端点消费；各端点安全事件接线处写入）。
    pub audit: AuditRepo,
    /// 构建日志存储（票 #73，ADR-0013）：grpc 落库（写）与 SSE 回放/下载
    /// （读，独立连接）两消费面。
    pub logs: BuildLogStore,
    /// 任务终态日志归档（本地后端；旧 SQLite logs 仍并行可读）。
    pub(crate) log_archives: LocalLogArchiveStore,
    /// Common destination for newly created builds; historical rows retain their backend.
    pub(crate) log_archive_backend: LogArchiveBackend,
    /// 产物字节存储（票 #74，ADR-0004）：Agent 上传端点（写）与下载端点
    /// （读）两消费面，布局 data/artifacts/<build_id>/<name>。
    pub artifacts: LocalDiskArtifactStore,
    /// 产物元数据仓储（票 #74，ADR-0004）：上传完成记行、列表/下载查询。
    pub artifact_meta: ArtifactMetadataRepo,
    /// 产物/项目异步删除任务：持久化 deleting 标记、失败与重试状态。
    pub deletions: sisyphus_store::artifacts::deletions::DeletionRepo,
    /// Persistence-owned upgrade metadata and generic object body workflow.
    /// Local bodies retain data/upgrade-packages/<package_name> (ADR-0017).
    pub upgrade_packages: UpgradePackageStore,
    /// Agent 通道会话注册表（票 #76，ADR-0011/0012/0017）：REST「经通道查询」
    /// （工作区/缓存列表）与升级指令下发的共享目的地。与 gRPC 服务同源
    /// （main.rs 经 `state.agent_sessions.clone()` 注入 grpc::service）。
    pub agent_sessions: Arc<SessionRegistry>,
    /// 编排引擎（票 B2c-T2，ADR-0006：统一触发入口 + 构建推进 + 任务终态
    /// 接线点；sched/grpc/REST 共享同一引擎与事件总线）。
    pub engine: Engine,
    /// 进程内事件总线（热通知，可丢，DB 重放兜底；sched 循环消费）。
    pub bus: EventBus,
    /// 主密钥（票 B2b-T6，ADR-0015）：首启由启动路径经
    /// [`crate::security::ensure_master_key`] 生成/读回后注入，机密写入路径
    /// 加密用。
    pub master_key: MasterKey,
    /// 用户自注册开关（config `[auth] registration_enabled`，默认关；
    /// register 端点的门，票 B2b-T4）。
    pub registration_enabled: bool,
    /// poll 触发器轮询节奏默认分钟（config `[triggers] poll_interval_minutes`，
    /// 默认 5，ADR-0016）：新建 poll 触发器未显式给节奏时取此值，进触发器
    /// spec（票 B2c-T6）。
    pub poll_interval_minutes: i64,
    /// `/metrics` 端点鉴权开关（config `[metrics] auth`，默认开，ADR-0019）：
    /// true = 需认证（Bearer PAT 任意登录角色）；false = 公开（仅限可信
    /// 内网，config 文档注明）。
    pub metrics_auth: bool,
    /// 可选 S3 客户端（票 #122：未配置为 None，制品库入口不可用）。
    pub s3: Option<Arc<S3Client>>,
    /// 产物大文件传输阈值与部署级限额（票 #124）。
    pub artifact_transfer_limits: ArtifactTransferLimits,
}

impl AppState {
    /// Read and consume this run's one-shot Setup token.
    pub fn take_setup_startup_token(&self) -> Option<String> {
        self.setup_app.take_startup_token()
    }

    pub(crate) async fn build_data_backend(
        &self,
        build_id: i64,
    ) -> Result<LogArchiveBackend, ApiError> {
        let build = self
            .builds
            .get(build_id)
            .await?
            .ok_or_else(|| ApiError::resource_not_found("构建不存在"))?;
        Ok(build.data_backend.unwrap_or(self.log_archive_backend))
    }

    /// 迁移期兼容入口：由 Server 组合根装配后只返回 HTTP 状态。
    ///
    /// 新的进程启动路径应使用 [`crate::Server::from_config`]，避免让 HTTP
    /// 状态成为 gRPC 或后台任务的依赖容器。
    pub async fn from_persistence(
        persistence: SqliteStore,
        data_dir: PathBuf,
        registration_enabled: bool,
        master_key: MasterKey,
        poll_interval_minutes: i64,
        retention_days: i64,
        metrics_auth: bool,
    ) -> Result<Self, sisyphus_store::database::StoreError> {
        Ok(crate::Server::from_persistence(
            persistence,
            data_dir,
            registration_enabled,
            master_key,
            poll_interval_minutes,
            retention_days,
            metrics_auth,
        )
        .await?
        .into_http_state())
    }

    /// Server 组合根的内部 HTTP 状态装配步骤。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn assemble(
        persistence: SqliteStore,
        data_dir: PathBuf,
        registration_enabled: bool,
        master_key: MasterKey,
        poll_interval_minutes: i64,
        retention_days: i64,
        metrics_auth: bool,
    ) -> Result<Self, sisyphus_store::database::StoreError> {
        let bus = EventBus::new();
        let users = persistence.users();
        let setup = Arc::new(users.clone());
        let setup_needed = setup.setup_needed().await?;
        let setup_access = if setup_needed {
            Some(SetupAccess::new())
        } else {
            None
        };
        let setup_completion = Arc::new(tokio::sync::Mutex::new(()));
        let setup_config_snapshot = crate::config::merge(
            data_dir.clone(),
            &crate::config::Overrides::default(),
            &crate::config::Overrides::default(),
            &crate::config::FileConfig::default(),
        )
        .expect("default startup configuration");
        let setup_app = SetupApplication::sqlite(
            persistence.clone(),
            setup_access.clone(),
            setup_config_snapshot.clone(),
            setup_completion.clone(),
            setup_needed,
        );
        // 指标 recorder 装配（ADR-0019，票 B5-T7）：组合根装配点安装全局
        // recorder（进程内只装一次）。装配后事件埋点与快照灌入即被记录，
        // `/metrics` 端点渲染同一 recorder。
        crate::metrics::install();
        let (logs, log_archives) = persistence.open_log_stores(&data_dir).await?;
        let agent_sessions = Arc::new(SessionRegistry::new());
        let agent_app = AgentApplication::sqlite(
            persistence.clone(),
            data_dir.join(crate::config::UPGRADE_PACKAGES_DIR),
            agent_sessions.clone(),
        );
        Ok(Self {
            object_app: ObjectApplication::sqlite(&persistence, retention_days),
            persistence: persistence.clone(),
            builds: persistence.builds(),
            jobs: persistence.jobs(),
            setup_app,
            data_dir: data_dir.clone(),
            projects: persistence.projects(),
            pipelines: persistence.pipelines(),
            users,
            sessions: persistence.sessions(),
            pats: persistence.pats(),
            pat_app: PatApplication::sqlite(persistence.pats(), persistence.audit()),
            identity_app: IdentityApplication::sqlite(
                persistence.clone(),
                master_key,
                registration_enabled,
                None,
            ),
            management_app: ManagementApplication::sqlite(persistence.clone(), master_key),
            agent_app,
            favorites: persistence.favorites(),
            members: persistence.members(),
            secrets: persistence.secrets(),
            scm_credentials: persistence.scm_credentials(),
            smtp_config: persistence.smtp_config(),
            agents: persistence.agents(),
            triggers: persistence.triggers(),
            audit: persistence.audit(),
            logs,
            log_archives,
            log_archive_backend: LogArchiveBackend::Local,
            artifacts: LocalDiskArtifactStore::new(data_dir.join(crate::config::ARTIFACTS_DIR)),
            artifact_meta: persistence.artifact_metadata(retention_days),
            deletions: persistence.deletions(),
            upgrade_packages: persistence.upgrade_package_store(LocalObjectStore::new(
                data_dir.join(crate::config::UPGRADE_PACKAGES_DIR),
            )),
            agent_sessions,
            engine: Engine::from_persistence(&persistence, master_key, bus.clone()),
            bus,
            master_key,
            registration_enabled,
            poll_interval_minutes,
            metrics_auth,
            s3: None,
            artifact_transfer_limits: ArtifactTransferLimits::default(),
        })
    }

    /// 注入可选 S3 客户端（启动校验通过后由 main 调用）。
    pub fn with_s3(mut self, s3: Option<S3Client>) -> Self {
        self.s3 = s3.map(Arc::new);
        self.identity_app = self.identity_app.clone().with_s3(self.s3.clone());
        self.log_archive_backend = if self.s3.is_some() {
            LogArchiveBackend::S3
        } else {
            LogArchiveBackend::Local
        };
        self.engine = self
            .engine
            .with_build_data_backend(self.log_archive_backend);
        self.log_archives = self.log_archives.with_s3(self.s3.clone());
        self.logs = self.logs.with_archive(self.log_archives.clone());
        self
    }

    /// 配置层已确保 s3 仅在 S3 客户端存在时选择。
    pub fn with_log_archive_backend(mut self, backend: LogArchiveBackend) -> Self {
        self.log_archive_backend = backend;
        self.engine = self.engine.with_build_data_backend(backend);
        self
    }

    /// Keep the Setup read model aligned with the configuration used at startup.
    pub fn with_setup_paths(mut self, config: &crate::config::Config) -> Self {
        self.setup_app = self.setup_app.with_config(config.clone());
        self
    }

    /// 启动 S3 multipart 过期会话清理循环。由生产组合根显式调用；测试
    /// 只注入客户端时不会意外生成常驻后台任务。
    pub fn start_multipart_cleanup(&self) {
        crate::server::start_multipart_cleanup_compat(self);
    }

    /// 覆盖产物传输限额/阈值（组合根配置注入；测试亦使用此缝）。
    pub fn with_artifact_transfer_limits(mut self, limits: ArtifactTransferLimits) -> Self {
        self.artifact_transfer_limits = limits;
        self
    }
}

/// 两种数据库后端共用的公开身份 handler。
pub(crate) fn identity_public_routes<S>(app: IdentityApplication) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/auth/login", post(auth::login))
        .route("/auth/register", post(auth::register))
        .with_state(app)
}

/// Agent registration routes shared by SQLite and PostgreSQL runtimes.
pub(crate) fn agent_public_routes<S>(app: AgentApplication) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/agent/register", post(agents::register))
        .layer(Extension(app))
}

/// Agent management, channel operations, and upgrade commands shared by both
/// database runtimes.
pub(crate) fn agent_protected_routes<S>(app: AgentApplication) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/agents/upgrade", post(agents::upgrade_all))
        .route("/agents", get(agents::list).post(agents::create))
        .route("/agents/{name}", get(agents::get_one).patch(agents::patch))
        .route("/agents/{name}/upgrade", post(agents::upgrade_one))
        .route(
            "/agents/{name}/workspace/list",
            post(agents::workspace_list),
        )
        .route(
            "/agents/{name}/workspace/clean",
            post(agents::workspace_clean),
        )
        .route("/agents/{name}/cache/list", post(agents::cache_list))
        .route("/agents/{name}/cache/delete", post(agents::cache_delete))
        .layer(Extension(app))
}

/// Upgrade package management routes shared by both database runtimes.
pub(crate) fn upgrade_package_protected_routes<S>(app: AgentApplication) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route(
            "/upgrade-packages",
            get(upgrade_packages::list).post(upgrade_packages::upload),
        )
        .route(
            "/upgrade-packages/{package_name}",
            delete(upgrade_packages::delete),
        )
        .layer(Extension(app))
}

/// Agent-token package download route shared by both database runtimes.
pub(crate) fn upgrade_package_agent_routes<S>(app: AgentApplication) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route(
            "/agent/upgrade-packages/{package_name}",
            get(upgrade_packages::download),
        )
        .layer(Extension(app))
}

/// 两种数据库后端共用的身份、用户、审计和全局配置 handler。
pub(crate) fn identity_protected_routes<S>(
    identity: IdentityApplication,
    pats: Option<PatApplication>,
) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let routes = Router::new()
        .route("/auth/logout", post(auth::logout))
        .route("/auth/me", get(auth::me))
        .route("/auth/password", post(auth::change_password))
        .route("/users", get(users::list).post(users::create))
        .route("/users/directory", get(users::directory))
        .route("/users/{name}", patch(users::patch))
        .route("/users/{name}/password", put(users::reset_password))
        .route("/audit", get(audit::list))
        .route("/config/smtp", get(smtp_config::get).put(smtp_config::put))
        .route("/config/s3", get(s3_config::get))
        .route(
            "/config/s3/test-connection",
            post(s3_config::test_connection),
        )
        .with_state(identity.clone());
    let routes = if let Some(pats) = pats {
        routes.merge(
            Router::new()
                .route("/auth/tokens", get(tokens::list).post(tokens::create))
                .route("/auth/tokens/{id}", delete(tokens::revoke))
                .with_state(pats),
        )
    } else {
        routes
    };
    routes
        .route_layer(from_fn(csrf::csrf_protect))
        .route_layer(from_fn_with_state(identity, auth::require_auth))
}

/// 两种数据库后端共用的项目管理、权限、收藏、机密、SCM 与删除 handler。
pub(crate) fn management_protected_routes<S>(
    management: ManagementApplication,
    identity: IdentityApplication,
) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/user/pipeline-favorites", get(favorites::list))
        .route(
            "/user/pipeline-favorites/{name}/{pipeline}",
            put(favorites::add).delete(favorites::remove),
        )
        .route("/projects", get(projects::list).post(projects::create))
        .route("/projects/scm-probe", post(scm::scm_probe))
        .route("/projects/scm-branches", post(scm::scm_branches))
        .route("/project-deletions", get(deletions::list_projects))
        .route(
            "/project-deletions/{id}/retry",
            post(deletions::retry_project),
        )
        .route(
            "/projects/{name}",
            get(projects::get_one)
                .patch(projects::update)
                .delete(projects::remove),
        )
        .route(
            "/projects/{name}/test-connection",
            post(scm::test_connection),
        )
        .route(
            "/projects/{name}/scm-credential",
            put(scm::put_scm_credential),
        )
        .route(
            "/projects/{name}/members",
            get(members::list).put(members::replace),
        )
        .route("/projects/{name}/secrets", get(secrets::list_secrets))
        .route(
            "/projects/{name}/secrets/{secret}",
            put(secrets::put_secret).delete(secrets::delete_secret),
        )
        .with_state(management)
        .route_layer(from_fn(csrf::csrf_protect))
        .route_layer(from_fn_with_state(identity, auth::require_auth))
}

pub(crate) fn map_management_error(
    error: ManagementError,
    validation_summary: &'static str,
) -> ApiError {
    match error {
        ManagementError::Validation(issues) => ApiError::validation(
            validation_summary,
            issues
                .into_iter()
                .map(|issue| error::ValidationIssue {
                    path: issue.path,
                    message: issue.message,
                })
                .collect(),
        ),
        ManagementError::NotFound(message) => ApiError::resource_not_found(message),
        ManagementError::Forbidden(message) => ApiError::forbidden(message),
        ManagementError::Conflict(message) => ApiError::conflict(message),
        ManagementError::Storage => ApiError::internal("management application", &"持久化失败"),
        ManagementError::Encryption => {
            ApiError::internal("management application", &"安全材料处理失败")
        }
    }
}

/// Pipeline、Trigger、Build 与 Overview 共用同一组 handler 和认证层。
pub(crate) fn execution_routes<S>(
    application: crate::application::execution::Application,
    identity: IdentityApplication,
) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/pipelines", get(pipelines::list))
        .route(
            "/projects/{name}/pipelines/{pipeline}",
            get(pipelines::get_definition).put(pipelines::put_definition),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/stats",
            get(pipelines::stats),
        )
        .route("/projects/{name}/builds", get(builds::list_project))
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds",
            get(builds::list).post(builds::trigger),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}",
            get(builds::detail),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/cancel",
            post(builds::cancel),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/rerun",
            post(builds::rerun),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/triggers",
            get(triggers::list).post(triggers::create),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/triggers/{kind}",
            get(triggers::get_one).patch(triggers::patch),
        )
        .route("/overview", get(overview::get))
        .with_state(application)
        .route_layer(from_fn(csrf::csrf_protect))
        .route_layer(from_fn_with_state(identity, auth::require_auth))
}

/// REST Router 组合根：与二进制 main 相同的装配，测试经
/// `tower::ServiceExt::oneshot` 进程内驱动（Spec B2a：不起 socket、
/// 不 spawn 进程）。`web_override_dir` 是静态资源本地覆盖目录
/// （数据目录 `web/` 子目录，B2a-T5），不存在即纯内嵌。
pub fn router(state: AppState, web_override_dir: PathBuf) -> Router {
    // /api/v1/ 业务端点。login/register 和 Setup 端点挂公开路由段；Setup
    // 配置与完成操作由独立短时授权把关，其余全部过用户认证中间件。
    // 层内未命中统一走 JSON
    // 404（route_layer 不罩 fallback，未匹配路由维持 404 形态不因认证状态
    // 改变）。
    let v1_public = auth::setup_routes(state.setup_app.clone())
        .merge(identity_public_routes::<AppState>(
            state.identity_app.clone(),
        ))
        .merge(
            Router::new()
                // 注册码兑 token（票 #57）：Agent 凭注册码换长期 token，此刻没有
                // token 只有注册码——公开端点（与 login 同档放行；注册码本身即
                // 高熵随机，哈希匹配即身份）。
                .merge(agent_public_routes::<AppState>(state.agent_app.clone())),
        );

    let v1_identity = identity_protected_routes::<AppState>(
        state.identity_app.clone(),
        Some(state.pat_app.clone()),
    );
    let v1_management = management_protected_routes::<AppState>(
        state.management_app.clone(),
        state.identity_app.clone(),
    );

    // Agent 产物面（票 #74，ADR-0007）：独立 agent token 认证中间件
    // （Bearer sisa_ 族；PAT/会话 401）——不与用户面认证/CSRF 中间件叠加
    // （Bearer 天然免疫 CSRF，且 Agent 无 cookie 语义）。
    let v1_agent_artifacts = Router::new()
        .route(
            "/agent/log-archives/{job_id}/{attempt}",
            post(logs::agent_archive_upload),
        )
        .route(
            "/agent/log-archives/{job_id}/{attempt}/upload-url",
            post(logs::agent_archive_grant),
        )
        .route(
            "/agent/log-archives/{job_id}/{attempt}/complete",
            post(logs::agent_archive_complete),
        )
        .route(
            "/agent/artifacts/{job_id}/sets",
            post(artifacts::agent_create_set),
        )
        .route(
            "/agent/artifacts/{job_id}/sets/{set_id}/publish",
            post(artifacts::agent_publish_set),
        )
        .route(
            "/agent/artifacts/{job_id}/sets/{set_id}/file",
            get(artifacts::agent_set_file),
        )
        .route(
            "/agent/artifacts/{job_id}/preflight",
            post(artifacts::agent_preflight),
        )
        .route(
            "/agent/artifacts/{job_id}/{name}",
            post(artifacts::agent_upload),
        )
        .route(
            "/agent/artifacts/{job_id}/{name}/upload-url",
            post(artifacts::agent_upload_url),
        )
        .route(
            "/agent/artifacts/{job_id}/{name}/complete",
            post(artifacts::agent_complete),
        )
        .route(
            "/agent/artifacts/{job_id}/downloads/{source_job}/{name}",
            get(artifacts::agent_download),
        )
        .route_layer(from_fn_with_state(
            state.clone(),
            artifacts::require_agent_auth,
        ));

    let v1_protected = Router::new()
        .route(
            "/projects/{name}/artifact-deletions",
            get(deletions::list),
        )
        .route(
            "/projects/{name}/artifact-deletions/{id}/retry",
            post(deletions::retry),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}",
            delete(builds::remove),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/jobs/{job}/attempts/{attempt}/logs",
            get(logs::download),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/jobs/{job}/attempts/{attempt}/logs/stream",
            get(logs::stream),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/artifacts",
            get(artifacts::list),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/artifact-sets",
            get(artifacts::list_sets),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/artifact-sets/{set_id}",
            delete(artifacts::delete_set),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/artifact-sets/{set_id}/file",
            get(artifacts::download_set_file),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/artifacts/{artifact}",
            get(artifacts::download),
        )
        .route(
            "/artifact-repository/artifacts",
            get(artifact_repository::list),
        )
        .route("/artifact-repository", get(artifact_repository::status))
        .route("/storage/consistency", get(consistency::get))
        .merge(upgrade_package_protected_routes::<AppState>(
            state.agent_app.clone(),
        ))
        // 全量升级（静态段置于 /agents/{name} 前，免被动态段捕获）。
        .merge(agent_protected_routes::<AppState>(state.agent_app.clone()))
        // 概览快照（票 B5-T7，ADR-0019）：任意登录角色（挂在受保护段——认证
        // 中间件把关「谁在说话」；概览是全局运行态，无项目权限细分）。静态段
        // 置于业务端点之后，与 /audit 同级（非项目域全局资源）。
        .route("/log-archives", get(log_archives::backlog))
        .route("/log-archives/{job_id}/{attempt}/lost", post(log_archives::mark_lost))
        .route("/projects/{name}/pipelines/{pipeline}/builds/{number}/jobs/{job}/attempts/{attempt}/logs/status", get(log_archives::status))
        // 层序（route_layer 后加者在外、先跑）：认证（401）在外层把关
        // 「谁在说话」（cookie 会话 / Bearer PAT 双通道，票 B2b-T3）；
        // CSRF（403）在其内层，只拦「已过认证且以 cookie 认证」的非安全
        // 方法请求——Bearer 面天然免疫（票 B2b-T2）。
        .route_layer(from_fn(csrf::csrf_protect))
        .route_layer(from_fn_with_state(
            state.identity_app.clone(),
            auth::require_auth,
        ));

    // metrics 鉴权开关在 with_state 移走 state 前取值（构造 /metrics 路由
    // 仍要读）。
    let metrics_auth = state.metrics_auth;
    let metrics_state = state.identity_app.clone();
    let v1 = v1_public
        .merge(v1_agent_artifacts)
        .merge(upgrade_package_agent_routes::<AppState>(
            state.agent_app.clone(),
        ))
        .merge(v1_identity)
        .merge(v1_management)
        .merge(v1_protected)
        .merge(execution_routes(
            crate::application::execution::Application::sqlite(
                state.persistence.clone(),
                state.engine.clone(),
                state.poll_interval_minutes,
            ),
            state.identity_app.clone(),
        ))
        .fallback(api_not_found)
        .with_state(state);

    // /metrics（票 B5-T7，ADR-0019）：Prometheus 文本端点，挂根路由（非
    // /api/v1 下——Prometheus 抓取惯例路径）。鉴权按 config `[metrics]
    // auth`：默认开（Bearer PAT 任意登录角色，复用业务认证中间件）；关闭
    // 则公开（仅限可信内网，config 文档注明）。不单开端口——与业务同端口
    // 8080，路由层合并进同一 app。
    let metrics_router = if metrics_auth {
        Router::new()
            .route("/metrics", get(metrics::get))
            .route_layer(from_fn_with_state(metrics_state, auth::require_auth))
    } else {
        Router::new().route("/metrics", get(metrics::get))
    };

    let app = Router::new()
        .route("/healthz", get(health::healthz))
        .merge(metrics_router)
        .nest("/api/v1", v1)
        .fallback(fallback)
        .with_state(web_override_dir);

    // 开发期文档路由（Spec B2a §3：Swagger UI 挂载仅开发期；ADR-0005 只定
    // 「挂进路由」，debug 构建暴露、release 不暴露）。
    #[cfg(debug_assertions)]
    let app = {
        use utoipa::OpenApi as _;
        app.merge(
            utoipa_swagger_ui::SwaggerUi::new("/swagger-ui")
                .url("/api-docs/openapi.json", ApiDoc::openapi()),
        )
    };

    app
}

/// 根层未命中兜底：`/api` 前缀回统一 JSON 404（客户端可稳定解析错误形态，
/// 不落 SPA fallback）；其余走静态资源解析（B2a-T5：覆盖目录 → 内嵌 →
/// index.html fallback）。
async fn fallback(State(web_override_dir): State<PathBuf>, uri: Uri) -> Response {
    if uri.path().starts_with("/api") {
        api_not_found().await
    } else {
        web::serve(&web_override_dir, uri.path())
    }
}

/// `/api/v1` 层内未命中：统一 JSON 404。
async fn api_not_found() -> Response {
    ApiError::not_found().into_response()
}
