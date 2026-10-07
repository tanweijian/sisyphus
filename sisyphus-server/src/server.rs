//! Server 进程级组合根，拥有运行能力并为各传输与后台任务派生窄状态。

mod runtime;

use std::path::PathBuf;
use std::sync::Arc;

use sisyphus_store::{
    SqliteStore,
    execution::{BuildRepo, JobRepo},
    triggers::TriggerRepo as PersistenceTriggerRepo,
};

use crate::agents::Application as AgentApplication;
use crate::api::AppState;
use crate::config::ArtifactTransferLimits;
use crate::config::Config;
use crate::config::LogArchiveBackend;
use crate::deletion::DeletionWorker;
use crate::engine::Engine;
use crate::events::EventBus;
use crate::grpc::GrpcRuntime;
use crate::grpc::SessionRegistry;
use crate::identity::Application as IdentityApplication;
use crate::management::Application as ManagementApplication;
use crate::notify::{Notifier, SmtpSender};
use crate::pat::Application as PatApplication;
use crate::sched::{JobDispatcher, Scheduler};
use crate::scm::{ScmBins, ScmProbe, SystemScmProbe};
use crate::security::MasterKey;
use crate::setup::Application as SetupApplication;
use crate::setup_access::SetupAccess;
use crate::trigger::TriggerEngine;
use sisyphus_storage::object_store::LocalObjectStore;
use sisyphus_store::agents::sqlite::AgentRepo;
use sisyphus_store::agents::upgrade_packages::UpgradePackageStore;
use sisyphus_store::artifacts::publication::{ArtifactPublication, PublicationError};
use sisyphus_store::artifacts::repository::ArtifactMetadataRepo;
use sisyphus_store::artifacts::repository::LocalDiskArtifactStore;
use sisyphus_store::database::StoreError;
use sisyphus_store::instance_settings::InstanceSettingsRepo;
use sisyphus_store::logs::BuildLogStore;
use sisyphus_store::logs::LocalLogArchiveStore;
use sisyphus_store::maintenance::cleanup::CleanupReport;
use sisyphus_store::object_store::S3Client;
use sisyphus_store::object_store::{S3Config, StorageError};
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
/// 删除执行器裁剪本地构建数据所需的单一应用能力。
#[derive(Debug, Clone)]
pub(crate) struct BuildDataCleanup {
    persistence: SqliteStore,
}

impl BuildDataCleanup {
    pub(crate) async fn delete(
        &self,
        artifacts_root: &std::path::Path,
        build_id: i64,
    ) -> Result<CleanupReport, StoreError> {
        self.persistence
            .delete_build_data(artifacts_root, build_id, None)
            .await
    }
}

#[derive(Clone)]
struct MultipartCleanup {
    artifact_meta: ArtifactMetadataRepo,
    s3: Option<Arc<S3Client>>,
}

impl MultipartCleanup {
    async fn run_once(&self) -> Result<(), PublicationError> {
        let Some(s3) = self.s3.as_ref() else {
            return Ok(());
        };
        ArtifactPublication::new(&self.artifact_meta)
            .cleanup_expired(s3.as_ref())
            .await
    }
}

/// SQLite 进程组合根：拥有运行能力，并向各 adapter 注入窄状态。
#[derive(Debug, Clone)]
pub struct Server {
    retention_days: i64,
    runtime_policy: sisyphus_store::instance_settings::RuntimePolicy,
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
    /// 实例设置仓储：通知每次读取最新 SMTP，凭据保持加密。
    pub instance_settings: InstanceSettingsRepo,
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
    /// 用户自注册开关（数据库启动快照，默认关；
    /// register 端点的门，票 B2b-T4）。
    pub registration_enabled: bool,
    /// poll 触发器轮询节奏默认分钟（数据库实例设置的当前 poll_interval_minutes 快照，
    /// 默认 5，ADR-0016）：新建 poll 触发器未显式给节奏时取此值，进触发器
    /// spec（票 B2c-T6）。
    pub poll_interval_minutes: i64,
    /// `/metrics` 端点鉴权开关（数据库启动快照，默认开，ADR-0019）：
    /// true = 需认证（Bearer PAT 任意登录角色）；false = 公开（仅限可信
    /// 内网，管理页面说明）。
    pub metrics_auth: bool,
    /// 可选 S3 客户端（票 #122：未配置为 None，制品库入口不可用）。
    pub s3: Option<Arc<S3Client>>,
    /// 产物大文件传输阈值与部署级限额（票 #124）。
    pub artifact_transfer_limits: ArtifactTransferLimits,
}

impl Server {
    /// Immutable policy captured when business services are assembled.
    pub fn runtime_policy(&self) -> sisyphus_store::instance_settings::RuntimePolicy {
        self.runtime_policy
    }

    /// Read and consume this run's one-shot Setup token.
    pub fn take_setup_startup_token(&self) -> Option<String> {
        self.setup_app.take_startup_token()
    }

    /// 从业务持久化与配置装配 SQLite 进程能力。
    pub async fn from_persistence(
        persistence: SqliteStore,
        data_dir: PathBuf,
        master_key: MasterKey,
    ) -> Result<Self, sisyphus_store::database::StoreError> {
        let effective_settings = persistence.instance_settings().get().await?;
        let runtime_policy = effective_settings.runtime;
        let poll_interval_minutes = runtime_policy.poll_interval_minutes;
        let retention_days = runtime_policy.retention_days;
        let effective_storage = persistence.instance_settings().get_build_storage().await?;
        let s3_config = crate::build_storage::decode(&effective_storage, &master_key)
            .map_err(|_| StoreError::Invalid("S3 凭据解密失败".into()))?;
        let s3 = persistence
            .prepare_s3(s3_config.as_ref())
            .await
            .map_err(|_| StoreError::Invalid("S3 后端启动校验失败".into()))?;
        let storage_backend =
            crate::config::BuildDataBackend::parse(&effective_storage.build_data_backend)?;
        let artifact_transfer_limits = persistence
            .instance_settings()
            .get_artifact_transfer()
            .await?;
        let registration_enabled = effective_settings.registration_enabled;
        let metrics_auth = effective_settings.metrics_auth;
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
            crate::directories::Directories {
                config: data_dir.clone(),
                data: data_dir.clone(),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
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
            runtime_policy,
            retention_days,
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
                effective_settings,
                None,
            )
            .with_storage(effective_storage, data_dir.clone())
            .with_artifact_transfer(artifact_transfer_limits),
            management_app: ManagementApplication::sqlite(persistence.clone(), master_key),
            agent_app,
            favorites: persistence.favorites(),
            members: persistence.members(),
            secrets: persistence.secrets(),
            scm_credentials: persistence.scm_credentials(),
            instance_settings: persistence.instance_settings(),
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
            artifact_transfer_limits,
        }
        .with_s3(s3)
        .with_log_archive_backend(storage_backend))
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
        spawn_multipart_cleanup(multipart_cleanup(self));
    }

    /// 覆盖产物传输限额/阈值（组合根配置注入；测试亦使用此缝）。
    pub fn with_artifact_transfer_limits(mut self, limits: ArtifactTransferLimits) -> Self {
        self.artifact_transfer_limits = limits;
        self.identity_app = self.identity_app.with_artifact_transfer(limits);
        self
    }
}

impl Server {
    /// 由类型化配置与业务持久化组合根装配完整 Server。
    pub async fn from_config(
        persistence: SqliteStore,
        config: &Config,
        master_key: MasterKey,
    ) -> Result<Self, StoreError> {
        Ok(
            Self::from_persistence(persistence, config.data_dir.clone(), master_key)
                .await?
                .with_setup_paths(config),
        )
    }

    /// 启用 SQLite 后台任务和 Agent 通道。完成引导与正常启动共用同一装配，
    /// 调用方持有监听入口和实例锁，且只调用一次。
    pub async fn serve_grpc(
        self,
        config: Config,
        listener: tokio::net::TcpListener,
    ) -> Result<(), tonic::transport::Error> {
        runtime::run(self, Arc::new(config), listener).await
    }

    /// 为唯一 HTTP Router 装配传输所需的应用能力。
    pub fn http_state(&self) -> AppState {
        AppState {
            setup_app: self.setup_app.clone(),
            identity_app: self.identity_app.clone(),
            management_app: self.management_app.clone(),
            agent_app: self.agent_app.clone(),
            pat_app: self.pat_app.clone(),
            execution_app: crate::execution::Application::sqlite(
                self.persistence.clone(),
                self.engine.clone(),
                self.poll_interval_minutes,
                self.management_app.clone(),
            ),
            transfer_app: crate::transfer::Application::sqlite(
                self.persistence.clone(),
                self.logs.clone(),
                self.log_archives.clone(),
                self.agent_sessions.clone(),
                self.bus.clone(),
                crate::transfer::Settings {
                    data_dir: self.data_dir.clone(),
                    retention_days: self.retention_days,
                    s3: self.s3.clone(),
                    backend: self.log_archive_backend,
                    limits: self.artifact_transfer_limits,
                    management: self.management_app.clone(),
                },
            ),
            metrics_auth: self.metrics_auth,
        }
    }

    /// 为 Agent gRPC adapter 生成窄运行状态。
    pub fn grpc_runtime(&self) -> GrpcRuntime {
        grpc_runtime(self)
    }

    /// 为构建终态通知任务生成窄运行状态。
    pub fn notifier(&self) -> Notifier {
        notifier(self)
    }

    /// 为异步对象删除任务生成窄运行状态。
    pub fn deletion_worker(&self) -> DeletionWorker {
        deletion_worker(self)
    }

    /// 使用 Server 共享的编排能力与业务仓储装配调度器。
    pub fn scheduler(
        &self,
        dispatcher: Arc<dyn JobDispatcher>,
        orphan_grace_minutes: i64,
    ) -> Scheduler {
        Scheduler::new(
            self.engine.clone(),
            &self.persistence,
            dispatcher,
            orphan_grace_minutes,
        )
    }

    /// Agent 会话注册表；REST 日志/升级面与 gRPC 共用同一实例。
    pub fn agent_sessions(&self) -> Arc<SessionRegistry> {
        self.agent_sessions.clone()
    }

    /// 进程内热事件总线。
    pub fn event_bus(&self) -> EventBus {
        self.bus.clone()
    }

    /// 用 Server 持有的持久化能力验证并准备可选 S3 adapter。
    pub async fn prepare_s3(
        &self,
        config: Option<&S3Config>,
    ) -> Result<Option<S3Client>, StorageError> {
        self.persistence.prepare_s3(config).await
    }

    /// 使用 Server 安全材料构造生产 SMTP sender。
    pub fn smtp_sender(&self) -> SmtpSender {
        SmtpSender::new(self.master_key)
    }

    /// 装配触发器后台引擎，不向启动路径暴露 persistence 或安全材料。
    pub fn trigger_engine(&self) -> TriggerEngine {
        TriggerEngine::from_persistence(
            self.engine.clone(),
            &self.persistence,
            Arc::new(SystemScmProbe::new(
                self.scm_credentials.clone(),
                self.master_key,
                ScmBins::default(),
            )) as Arc<dyn ScmProbe>,
        )
    }

    /// 启动每日构建数据清理任务并返回生命周期句柄。
    pub fn spawn_daily_cleanup(&self, config: &Config) -> tokio::task::JoinHandle<()> {
        let persistence = self.persistence.clone();
        let artifacts_root = config.data_dir.join(crate::config::ARTIFACTS_DIR);
        let retention_days = self.runtime_policy.retention_days;
        let log_retention_days = self.runtime_policy.log_retention_days;
        let s3 = self.s3.clone();
        tokio::spawn(async move {
            persistence
                .run_daily_cleanup(artifacts_root, retention_days, log_retention_days, s3)
                .await;
        })
    }
}

fn grpc_runtime(state: &Server) -> GrpcRuntime {
    GrpcRuntime::new(
        state.agent_app.clone(),
        state.jobs.clone(),
        state.logs.clone(),
        state.log_archives.clone(),
        state.bus.clone(),
        state.agent_sessions.clone(),
    )
}

fn notifier(state: &Server) -> Notifier {
    Notifier::new(state.builds.clone(), state.instance_settings.clone())
}

fn deletion_worker(state: &Server) -> DeletionWorker {
    DeletionWorker::new(
        BuildDataCleanup {
            persistence: state.persistence.clone(),
        },
        state.deletions.clone(),
        state.artifacts.root().to_path_buf(),
        state.s3.clone(),
    )
}

fn multipart_cleanup(state: &Server) -> MultipartCleanup {
    MultipartCleanup {
        artifact_meta: state.artifact_meta.clone(),
        s3: state.s3.clone(),
    }
}

fn spawn_multipart_cleanup(cleanup: MultipartCleanup) {
    if cleanup.s3.is_some() && tokio::runtime::Handle::try_current().is_ok() {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
            interval.tick().await;
            loop {
                interval.tick().await;
                if let Err(error) = cleanup.run_once().await {
                    tracing::warn!(error = ?error, "清理过期 multipart 上传失败，稍后重试");
                }
            }
        });
    }
}
