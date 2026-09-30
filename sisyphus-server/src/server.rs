//! Server 进程级组合根。
//!
//! 组合根位于 HTTP adapter 之外，负责把配置衍生值、安全材料、事件总线、
//! Agent 会话、应用能力与后台任务协作者装配为同一组进程能力。HTTP 只拿
//! [`AppState`]；gRPC、通知、删除与调度各自拿窄运行状态。

use std::path::PathBuf;
use std::sync::Arc;

use sisyphus_persistence::SqlitePersistence;
use sisyphus_persistence::artifacts::publication::{ArtifactPublication, PublicationError};
use sisyphus_persistence::artifacts::repository::ArtifactMetadataRepo;
use sisyphus_persistence::database::StoreError;
use sisyphus_persistence::logs::agent_log_buffers::LogBufferReport;
use sisyphus_persistence::maintenance::cleanup::CleanupReport;
use sisyphus_persistence::object_store::{S3Client, S3Config, StorageError};

use crate::api::AppState;
use crate::config::{Config, LogArchiveBackend};
use crate::deletion::DeletionWorker;
use crate::engine::Engine;
use crate::events::EventBus;
use crate::grpc::{GrpcRuntime, SessionRegistry};
use crate::notify::{Notifier, SmtpSender};
use crate::sched::{JobDispatcher, Scheduler};
use crate::scm::{ScmBins, ScmProbe, SystemScmProbe};
use crate::security::MasterKey;
use crate::trigger::TriggerEngine;

/// gRPC 日志缓冲上报所需的单一应用能力。
#[derive(Debug, Clone)]
pub(crate) struct AgentLogBufferReports {
    persistence: SqlitePersistence,
}

impl AgentLogBufferReports {
    pub(crate) async fn report(
        &self,
        agent_id: i64,
        report: &LogBufferReport,
    ) -> Result<(), StoreError> {
        self.persistence
            .report_agent_log_buffer(agent_id, report)
            .await
    }
}

/// 删除执行器裁剪本地构建数据所需的单一应用能力。
#[derive(Debug, Clone)]
pub(crate) struct BuildDataCleanup {
    persistence: SqlitePersistence,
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

/// 单个 Server 进程的组合根。
///
/// 该类型是进程级能力的所有者。传输 adapter 与后台任务只获得由它派生的
/// 窄状态，避免把 HTTP 状态当作整个进程的依赖容器。
#[derive(Debug, Clone)]
pub struct Server {
    http: AppState,
    persistence: SqlitePersistence,
    engine: Engine,
    bus: EventBus,
    agent_sessions: Arc<SessionRegistry>,
    master_key: MasterKey,
}

impl Server {
    /// 由类型化配置与业务持久化组合根装配完整 Server。
    pub async fn from_config(
        persistence: SqlitePersistence,
        config: &Config,
        master_key: MasterKey,
    ) -> Result<Self, StoreError> {
        Ok(Self::from_persistence(
            persistence,
            config.data_dir.clone(),
            config.registration_enabled,
            master_key,
            config.poll_interval_minutes,
            config.retention_days,
            config.metrics_auth,
        )
        .await?
        .with_artifact_transfer_limits(config.artifact_transfer_limits)
        .with_setup_paths(config))
    }

    /// 低层装配入口；保留给集成测试和迁移期兼容入口使用。
    #[allow(clippy::too_many_arguments)]
    pub async fn from_persistence(
        persistence: SqlitePersistence,
        data_dir: PathBuf,
        registration_enabled: bool,
        master_key: MasterKey,
        poll_interval_minutes: i64,
        retention_days: i64,
        metrics_auth: bool,
    ) -> Result<Self, StoreError> {
        let http = AppState::assemble(
            persistence.clone(),
            data_dir,
            registration_enabled,
            master_key,
            poll_interval_minutes,
            retention_days,
            metrics_auth,
        )
        .await?;
        Ok(Self {
            persistence,
            engine: http.engine.clone(),
            bus: http.bus.clone(),
            agent_sessions: http.agent_sessions.clone(),
            master_key,
            http,
        })
    }

    /// 注入已验证的可选 S3 adapter。
    pub fn with_s3(mut self, s3: Option<S3Client>) -> Self {
        self.http = self.http.with_s3(s3);
        self.engine = self.http.engine.clone();
        self
    }

    /// 选择新构建使用的日志/产物后端。
    pub fn with_log_archive_backend(mut self, backend: LogArchiveBackend) -> Self {
        self.http = self.http.with_log_archive_backend(backend);
        self.engine = self.http.engine.clone();
        self
    }

    fn with_setup_paths(mut self, config: &Config) -> Self {
        self.http = self.http.with_setup_paths(config);
        self
    }

    fn with_artifact_transfer_limits(
        mut self,
        limits: crate::config::ArtifactTransferLimits,
    ) -> Self {
        self.http = self.http.with_artifact_transfer_limits(limits);
        self
    }

    /// 为 HTTP adapter 生成只含 handler 所需能力的状态。
    pub fn http_state(&self) -> AppState {
        self.http.clone()
    }

    /// 消费组合根并返回 HTTP 状态；仅供迁移期兼容构造入口使用。
    pub(crate) fn into_http_state(self) -> AppState {
        self.http
    }

    /// 为 Agent gRPC adapter 生成窄运行状态。
    pub fn grpc_runtime(&self) -> GrpcRuntime {
        grpc_runtime(&self.http)
    }

    /// 为构建终态通知任务生成窄运行状态。
    pub fn notifier(&self) -> Notifier {
        notifier(&self.http)
    }

    /// 为异步对象删除任务生成窄运行状态。
    pub fn deletion_worker(&self) -> DeletionWorker {
        deletion_worker(&self.http)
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
                self.http.scm_credentials.clone(),
                self.master_key,
                ScmBins::default(),
            )) as Arc<dyn ScmProbe>,
        )
    }

    /// 启动每日构建数据清理任务并返回生命周期句柄。
    pub fn spawn_daily_cleanup(&self, config: &Config) -> tokio::task::JoinHandle<()> {
        let persistence = self.persistence.clone();
        let artifacts_root = config.data_dir.join(crate::config::ARTIFACTS_DIR);
        let retention_days = config.retention_days;
        let log_retention_days = config.log_retention_days;
        let s3 = self.http.s3.clone();
        tokio::spawn(async move {
            persistence
                .run_daily_cleanup(artifacts_root, retention_days, log_retention_days, s3)
                .await;
        })
    }

    /// 读取并销毁本次启动的 Setup token。
    pub fn take_setup_startup_token(&self) -> Option<String> {
        self.http
            .setup_access
            .as_ref()
            .and_then(|access| access.take_startup_token())
    }

    /// 启动 S3 multipart 过期会话清理循环。
    pub fn start_multipart_cleanup(&self) {
        spawn_multipart_cleanup(multipart_cleanup(&self.http));
    }
}

fn grpc_runtime(state: &AppState) -> GrpcRuntime {
    GrpcRuntime::new(
        AgentLogBufferReports {
            persistence: state.persistence.clone(),
        },
        state.agents.clone(),
        state.jobs.clone(),
        state.logs.clone(),
        state.log_archives.clone(),
        state.bus.clone(),
        state.agent_sessions.clone(),
    )
}

fn notifier(state: &AppState) -> Notifier {
    Notifier::new(state.builds.clone(), state.smtp_config.clone())
}

fn deletion_worker(state: &AppState) -> DeletionWorker {
    DeletionWorker::new(
        BuildDataCleanup {
            persistence: state.persistence.clone(),
        },
        state.deletions.clone(),
        state.artifacts.root().to_path_buf(),
        state.s3.clone(),
    )
}

fn multipart_cleanup(state: &AppState) -> MultipartCleanup {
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

pub(crate) fn start_multipart_cleanup_compat(state: &AppState) {
    spawn_multipart_cleanup(multipart_cleanup(state));
}

pub(crate) async fn cleanup_expired_multipart_uploads(
    state: &AppState,
) -> Result<(), PublicationError> {
    multipart_cleanup(state).run_once().await
}

// Expand 阶段的兼容转发：现有测试和调用方仍可把 HTTP 状态交给旧函数名，
// 转换发生在 Server 组合模块，非 HTTP 模块本身不再依赖 `api`。
impl From<AppState> for GrpcRuntime {
    fn from(state: AppState) -> Self {
        Self::from(&state)
    }
}

impl From<&AppState> for GrpcRuntime {
    fn from(state: &AppState) -> Self {
        grpc_runtime(state)
    }
}

impl From<AppState> for Notifier {
    fn from(state: AppState) -> Self {
        Self::from(&state)
    }
}

impl From<&AppState> for Notifier {
    fn from(state: &AppState) -> Self {
        notifier(state)
    }
}

impl From<AppState> for DeletionWorker {
    fn from(state: AppState) -> Self {
        Self::from(&state)
    }
}

impl From<&AppState> for DeletionWorker {
    fn from(state: &AppState) -> Self {
        deletion_worker(state)
    }
}
