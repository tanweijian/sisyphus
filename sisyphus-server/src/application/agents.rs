//! Agent 管理、升级与通道协作应用能力。
//!
//! Agent 是 Server 同时被 REST、gRPC 和调度消费的垂直能力。SQLite 与
//! PostgreSQL 的仓储差异在本模块内收口，传输层只处理认证、CSRF、DTO 和
//! HTTP 错误映射。

use std::{path::PathBuf, sync::Arc};

use async_trait::async_trait;
use sisyphus_proto::agent::{ChannelMessage, channel_message::Kind};
use sisyphus_store::agents::upgrade_packages::{
    NewUpgradePackage, UpgradePackageMeta, UpgradePackageStore,
};
use sisyphus_store::object_store::{LocalObjectStore, ObjectStream};
use sisyphus_store::{
    PostgresStore, SqliteStore,
    agents::{AgentRow, AgentVersion, NewAgent, PendingUpgrade},
    database::StoreError,
    logs::agent_log_buffers::LogBufferReport,
    security::audit::AuditEvent,
};

use crate::grpc::{AwaitError, AwaitKind, SessionRegistry};

const TOKEN_ATTEMPTS: usize = 3;
pub(crate) const REGISTER_CODE_TTL_MS: i64 = 24 * 60 * 60 * 1000;

pub(crate) fn agent_upgrade_download_path(package_name: &str) -> String {
    format!("/api/v1/agent/upgrade-packages/{package_name}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ValidationIssue {
    pub path: String,
    pub message: String,
}

#[derive(Debug)]
pub(crate) enum Error {
    Validation(Vec<ValidationIssue>),
    Conflict(String),
    NotFound(String),
    Forbidden(String),
    Storage(StoreError),
    TokenGeneration,
}

impl From<StoreError> for Error {
    fn from(error: StoreError) -> Self {
        Self::Storage(error)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CreateInput {
    pub name: String,
    pub custom_labels: Option<Vec<String>>,
    pub max_concurrency: Option<i32>,
    pub now: i64,
    pub actor: String,
}

#[derive(Debug, Clone)]
pub(crate) struct Created {
    pub token: String,
    pub register_code: String,
    pub row: AgentRow,
}

#[derive(Debug, Clone)]
pub(crate) struct RegisterInput {
    pub name: String,
    pub register_code: String,
    pub now: i64,
}

#[derive(Debug, Clone)]
pub(crate) struct Registered {
    pub token: String,
    pub agent_name: String,
}

#[derive(Debug, Clone)]
pub(crate) struct PatchInput {
    pub name: String,
    pub disabled: Option<bool>,
    pub max_concurrency: Option<i32>,
    pub custom_labels: Option<Vec<String>>,
    pub actor: String,
    pub now: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UpgradeIssued {
    pub package_name: String,
    pub issued: u64,
    pub skipped: u64,
}

/// REST 与 gRPC 共用的通道投递抽象。
#[async_trait]
pub(crate) trait AgentSessions: Send + Sync {
    async fn send(&self, agent_id: i64, message: ChannelMessage) -> Result<bool, String>;
    async fn send_and_await(
        &self,
        agent_id: i64,
        message: ChannelMessage,
        kind: AwaitKind,
    ) -> Result<ChannelMessage, AwaitError>;
}

#[async_trait]
impl AgentSessions for SessionRegistry {
    async fn send(&self, agent_id: i64, message: ChannelMessage) -> Result<bool, String> {
        SessionRegistry::send(self, agent_id, message)
            .await
            .map_err(|error| error.to_string())
    }

    async fn send_and_await(
        &self,
        agent_id: i64,
        message: ChannelMessage,
        kind: AwaitKind,
    ) -> Result<ChannelMessage, AwaitError> {
        SessionRegistry::send_and_await(self, agent_id, message, kind).await
    }
}

#[derive(Clone)]
enum Backend {
    Sqlite(SqliteStore),
    Postgres(Arc<tokio::sync::RwLock<Option<PostgresStore>>>),
}

/// A decorated row used by management views without exposing a database repo.
#[derive(Debug)]
pub(crate) struct Snapshot {
    pub row: AgentRow,
    pub active_jobs: i64,
    pub log_buffer: Option<LogBufferReport>,
    pub server_version: AgentVersion,
}

/// Backend-neutral Agent application capability.
#[derive(Clone)]
pub(crate) struct Application {
    backend: Backend,
    packages_root: PathBuf,
    sessions: Arc<dyn AgentSessions>,
}

impl std::fmt::Debug for Application {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentApplication")
            .field(
                "backend",
                &match self.backend {
                    Backend::Sqlite(_) => "sqlite",
                    Backend::Postgres(_) => "postgresql",
                },
            )
            .finish_non_exhaustive()
    }
}

impl Application {
    pub(crate) fn sqlite(
        persistence: SqliteStore,
        packages_root: PathBuf,
        sessions: Arc<SessionRegistry>,
    ) -> Self {
        Self {
            backend: Backend::Sqlite(persistence),
            packages_root,
            sessions,
        }
    }

    pub(crate) fn postgres(
        persistence: Arc<tokio::sync::RwLock<Option<PostgresStore>>>,
        packages_root: PathBuf,
        sessions: Arc<dyn AgentSessions>,
    ) -> Self {
        Self {
            backend: Backend::Postgres(persistence),
            packages_root,
            sessions,
        }
    }

    async fn postgres_store(&self) -> Result<PostgresStore, StoreError> {
        match &self.backend {
            Backend::Postgres(persistence) => persistence
                .read()
                .await
                .clone()
                .ok_or_else(|| StoreError::NotFound("PostgreSQL Setup 尚未完成".into())),
            Backend::Sqlite(_) => unreachable!("postgres adapter requested for sqlite"),
        }
    }

    async fn insert(&self, input: NewAgent) -> Result<AgentRow, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.agents().create(input).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .create_agent(input)
                    .await
            }
        }
    }

    pub(crate) async fn create(&self, input: CreateInput) -> Result<Created, Error> {
        let name = input.name.trim();
        let mut issues =
            validate_name_and_spec(name, input.max_concurrency, input.custom_labels.as_deref());
        if !issues.is_empty() {
            return Err(Error::Validation(std::mem::take(&mut issues)));
        }
        let labels = serde_json::to_string(&input.custom_labels.unwrap_or_default())
            .expect("标签 JSON 序列化恒可成功");
        for _ in 0..TOKEN_ATTEMPTS {
            let token = crate::auth::generate_token(crate::auth::TokenFamily::Agent);
            let register_code = crate::auth::generate_register_code();
            match self
                .insert(NewAgent {
                    name: name.into(),
                    token_hash: crate::auth::token_hash(&token),
                    system_labels: "[]".into(),
                    custom_labels: labels.clone(),
                    max_concurrency: input.max_concurrency.unwrap_or(1),
                    register_code_hash: crate::auth::token_hash(&register_code),
                    register_code_expires_at: input.now + REGISTER_CODE_TTL_MS,
                })
                .await
            {
                Ok(row) => {
                    self.audit(
                        input.now,
                        &input.actor,
                        AuditEvent::AgentCreated,
                        Some(&serde_json::json!({ "agent": row.name }).to_string()),
                    )
                    .await
                    .map_err(Error::from)?;
                    return Ok(Created {
                        token,
                        register_code,
                        row,
                    });
                }
                Err(StoreError::Unique(_)) => {
                    if self.get_by_name(name).await?.is_some() {
                        return Err(Error::Conflict(format!("Agent 名已存在：{name}")));
                    }
                }
                Err(error) => return Err(Error::Storage(error)),
            }
        }
        Err(Error::TokenGeneration)
    }

    pub(crate) async fn register(&self, input: RegisterInput) -> Result<Registered, Error> {
        if input.name.trim().is_empty() || input.register_code.trim().is_empty() {
            let mut issues = Vec::new();
            if input.name.trim().is_empty() {
                issues.push(ValidationIssue {
                    path: "name".into(),
                    message: "构建机名不能为空".into(),
                });
            }
            if input.register_code.trim().is_empty() {
                issues.push(ValidationIssue {
                    path: "register_code".into(),
                    message: "注册码不能为空".into(),
                });
            }
            return Err(Error::Validation(issues));
        }
        let agent = self
            .find_by_register_code(&crate::auth::token_hash(&input.register_code))
            .await?
            .ok_or_else(|| Error::NotFound("注册码无效".into()))?;
        if agent.register_code_used {
            return Err(Error::Conflict("注册码已使用（一次性，兑完作废）".into()));
        }
        if agent
            .register_code_expires_at
            .is_some_and(|expires| input.now > expires)
        {
            return Err(Error::Forbidden("注册码已过期，请让管理员重新生成".into()));
        }
        if agent.disabled {
            return Err(Error::Forbidden("Agent 已停用，无法注册".into()));
        }
        let token = crate::auth::generate_token(crate::auth::TokenFamily::Agent);
        if !self
            .redeem_register_code(agent.id, &crate::auth::token_hash(&token), input.now)
            .await?
        {
            return Err(Error::Conflict("注册码已使用（一次性，兑完作废）".into()));
        }
        self.audit(
            input.now,
            &agent.name,
            AuditEvent::AgentRegistered,
            Some(&serde_json::json!({ "agent": agent.name }).to_string()),
        )
        .await
        .map_err(Error::from)?;
        Ok(Registered {
            token,
            agent_name: agent.name,
        })
    }

    pub(crate) async fn patch(&self, input: PatchInput) -> Result<AgentRow, Error> {
        let row = self
            .get_by_name(&input.name)
            .await?
            .ok_or_else(|| Error::NotFound(format!("Agent {} 不存在", input.name)))?;
        let issues = validate_name_and_spec(
            &row.name,
            input.max_concurrency,
            input.custom_labels.as_deref(),
        );
        if !issues.is_empty() {
            return Err(Error::Validation(issues));
        }
        if let Some(disabled) = input.disabled {
            self.set_disabled(row.id, disabled).await?;
            self.audit(
                input.now,
                &input.actor,
                if disabled {
                    AuditEvent::AgentDisabled
                } else {
                    AuditEvent::AgentEnabled
                },
                Some(&serde_json::json!({ "agent": row.name }).to_string()),
            )
            .await
            .map_err(Error::from)?;
        }
        if input.max_concurrency.is_some() || input.custom_labels.is_some() {
            let labels = input
                .custom_labels
                .as_ref()
                .map(|labels| serde_json::to_string(labels).expect("标签 JSON 序列化恒可成功"))
                .unwrap_or_else(|| row.custom_labels.clone());
            self.update_spec(
                row.id,
                input.max_concurrency.unwrap_or(row.max_concurrency),
                &labels,
            )
            .await?;
        }
        self.get(row.id)
            .await?
            .ok_or_else(|| Error::NotFound(format!("Agent {} 不存在", input.name)))
    }

    pub(crate) async fn upgrade_all(
        &self,
        package_name: &str,
        actor: &str,
        now: i64,
    ) -> Result<UpgradeIssued, Error> {
        let package = self
            .package(package_name)
            .await?
            .ok_or_else(|| Error::NotFound(format!("升级包 {package_name} 不存在")))?;
        let pending = PendingUpgrade {
            package_name: package.package_name.clone(),
            sha256: package.sha256.clone(),
            download_url: agent_upgrade_download_path(&package.package_name),
        };
        let command = crate::agent_protocol::upgrade_command(&pending);
        let mut issued = 0;
        let mut skipped = 0;
        let mut targets = Vec::new();
        for agent in self.list().await? {
            if agent.disabled {
                continue;
            }
            if agent.agent_version().unwrap_or(None) == Some(package.version) {
                skipped += 1;
                continue;
            }
            self.set_pending_upgrade(agent.id, &pending).await?;
            let _ = self
                .sessions_send(
                    agent.id,
                    ChannelMessage {
                        kind: Some(Kind::Upgrade(command.clone())),
                    },
                )
                .await;
            issued += 1;
            targets.push(agent.name);
        }
        self.audit(
            now,
            actor,
            AuditEvent::UpgradeCommandIssued,
            Some(
                &serde_json::json!({ "package": package.package_name, "agents": targets })
                    .to_string(),
            ),
        )
        .await?;
        Ok(UpgradeIssued {
            package_name: package.package_name,
            issued,
            skipped,
        })
    }

    pub(crate) async fn upgrade_one(
        &self,
        name: &str,
        package_name: &str,
        actor: &str,
        now: i64,
    ) -> Result<AgentRow, Error> {
        let row = self
            .get_by_name(name)
            .await?
            .ok_or_else(|| Error::NotFound(format!("Agent {name} 不存在")))?;
        let package = self
            .package(package_name)
            .await?
            .ok_or_else(|| Error::NotFound(format!("升级包 {package_name} 不存在")))?;
        if row.agent_version().unwrap_or(None) == Some(package.version) {
            return Err(Error::Conflict(format!(
                "Agent {name} 已在目标版本 {}.{}.{}",
                package.version.major, package.version.minor, package.version.patch
            )));
        }
        let pending = PendingUpgrade {
            package_name: package.package_name.clone(),
            sha256: package.sha256.clone(),
            download_url: agent_upgrade_download_path(&package.package_name),
        };
        self.set_pending_upgrade(row.id, &pending).await?;
        let _ = self
            .sessions_send(
                row.id,
                ChannelMessage {
                    kind: Some(Kind::Upgrade(crate::agent_protocol::upgrade_command(
                        &pending,
                    ))),
                },
            )
            .await;
        self.audit(
            now,
            actor,
            AuditEvent::UpgradeCommandIssued,
            Some(
                &serde_json::json!({ "package": package.package_name, "agents": [name] })
                    .to_string(),
            ),
        )
        .await?;
        self.get(row.id)
            .await?
            .ok_or_else(|| Error::NotFound(format!("Agent {name} 不存在")))
    }

    pub(crate) async fn find_active_by_hash(
        &self,
        hash: &str,
    ) -> Result<Option<AgentRow>, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.agents().find_active_by_hash(hash).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .agent_by_token(hash)
                    .await
            }
        }
    }

    pub(crate) async fn mark_online(
        &self,
        id: i64,
        labels: &str,
        at: i64,
    ) -> Result<bool, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.agents().mark_online(id, labels, None, at).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .mark_agent_online(id, labels, None, at)
                    .await
            }
        }
    }

    pub(crate) async fn heartbeat(
        &self,
        id: i64,
        labels: &str,
        disk_usage: Option<&str>,
        at: i64,
    ) -> Result<bool, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.agents().heartbeat(id, labels, disk_usage, at).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .agent_heartbeat(id, labels, disk_usage, at)
                    .await
            }
        }
    }

    pub(crate) async fn mark_offline(&self, id: i64, at: i64) -> Result<bool, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.agents().mark_offline(id, at).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .mark_agent_offline(id, at)
                    .await
            }
        }
    }

    pub(crate) async fn list_online(&self) -> Result<Vec<AgentRow>, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.agents().list_online().await,
            Backend::Postgres(_) => self.postgres_store().await?.agents().online_agents().await,
        }
    }

    pub(crate) async fn set_agent_version(
        &self,
        id: i64,
        version: &AgentVersion,
    ) -> Result<bool, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.agents().set_agent_version(id, version).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .set_agent_version(id, version)
                    .await
            }
        }
    }

    pub(crate) async fn clear_upgrade_state(&self, id: i64) -> Result<bool, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.agents().clear_upgrade_state(id).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .clear_upgrade_state(id)
                    .await
            }
        }
    }

    pub(crate) async fn clear_pending_upgrade(&self, id: i64) -> Result<bool, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.agents().clear_pending_upgrade(id).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .clear_pending_upgrade(id)
                    .await
            }
        }
    }

    pub(crate) async fn set_upgrade_status(
        &self,
        id: i64,
        phase: &str,
        error: Option<&str>,
    ) -> Result<bool, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.agents().set_upgrade_status(id, phase, error).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .set_upgrade_status(id, phase, error)
                    .await
            }
        }
    }

    pub(crate) async fn pending_upgrade_for(
        &self,
        id: i64,
    ) -> Result<Option<PendingUpgrade>, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store
                .agents()
                .get(id)
                .await?
                .map(|row| row.pending_upgrade())
                .transpose()
                .map(Option::flatten),
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .pending_upgrade_for(id)
                    .await
            }
        }
    }

    pub(crate) async fn report_log_buffer(
        &self,
        id: i64,
        report: &LogBufferReport,
    ) -> Result<(), StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.report_agent_log_buffer(id, report).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .report_agent_log_buffer(id, report)
                    .await
            }
        }
    }

    pub(crate) async fn find_by_register_code(
        &self,
        hash: &str,
    ) -> Result<Option<AgentRow>, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.agents().find_by_register_code(hash).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .agent_by_register_code(hash)
                    .await
            }
        }
    }

    pub(crate) async fn redeem_register_code(
        &self,
        id: i64,
        token_hash: &str,
        now: i64,
    ) -> Result<bool, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => {
                store
                    .agents()
                    .redeem_register_code(id, token_hash, now)
                    .await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .redeem_register_code(id, token_hash, now)
                    .await
            }
        }
    }

    pub(crate) async fn list(&self) -> Result<Vec<AgentRow>, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.agents().list().await,
            Backend::Postgres(_) => self.postgres_store().await?.agents().list_agents().await,
        }
    }

    pub(crate) async fn snapshot_stats(&self) -> Result<crate::snapshot::AgentStats, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.agents().snapshot_stats().await,
            Backend::Postgres(_) => Err(StoreError::NotFound(
                "PostgreSQL 调度快照尚未接入此应用能力".into(),
            )),
        }
    }

    pub(crate) async fn match_candidates(
        &self,
        preferred: Option<i64>,
        required: &[String],
    ) -> Result<Vec<i64>, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.agents().match_candidates(preferred, required).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .match_agents(preferred, required)
                    .await
            }
        }
    }

    pub(crate) async fn dispatch_job(
        &self,
        job_id: i64,
        agent_id: i64,
        at: i64,
    ) -> Result<bool, StoreError> {
        match &self.backend {
            Backend::Sqlite(_) => Err(StoreError::NotFound(
                "SQLite 调度通过 JobRepo 裁决 Agent 槽位".into(),
            )),
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .dispatch_job(job_id, agent_id, at)
                    .await
            }
        }
    }

    pub(crate) async fn pending_upgrade_resend(
        &self,
    ) -> Result<Vec<(i64, PendingUpgrade)>, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.agents().pending_upgrade_resend().await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .pending_upgrades()
                    .await
            }
        }
    }

    pub(crate) async fn get(&self, id: i64) -> Result<Option<AgentRow>, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.agents().get(id).await,
            Backend::Postgres(_) => self.postgres_store().await?.agents().agent(id).await,
        }
    }

    pub(crate) async fn get_by_name(&self, name: &str) -> Result<Option<AgentRow>, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.agents().get_by_name(name).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .agent_by_name(name)
                    .await
            }
        }
    }

    pub(crate) async fn set_disabled(&self, id: i64, disabled: bool) -> Result<bool, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.agents().set_disabled(id, disabled).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .set_agent_disabled(id, disabled)
                    .await
            }
        }
    }

    pub(crate) async fn update_spec(
        &self,
        id: i64,
        max_concurrency: i32,
        labels: &str,
    ) -> Result<bool, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => {
                store
                    .agents()
                    .update_spec(id, max_concurrency, labels)
                    .await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .update_agent(id, max_concurrency, labels)
                    .await
            }
        }
    }

    pub(crate) async fn active_jobs(&self, id: i64) -> Result<i64, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.jobs().active_by_agent(id).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .active_jobs_by_agent(id)
                    .await
            }
        }
    }

    pub(crate) async fn latest_log_buffer(
        &self,
        id: i64,
    ) -> Result<Option<LogBufferReport>, StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store.latest_agent_log_buffer(id).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .latest_agent_log_buffer(id)
                    .await
            }
        }
    }

    pub(crate) async fn snapshot(&self, row: AgentRow) -> Result<Snapshot, StoreError> {
        Ok(Snapshot {
            active_jobs: self.active_jobs(row.id).await?,
            log_buffer: self.latest_log_buffer(row.id).await?,
            server_version: self.server_version(),
            row,
        })
    }

    pub(crate) fn server_version(&self) -> AgentVersion {
        AgentVersion::server()
    }

    pub(crate) async fn set_pending_upgrade(
        &self,
        id: i64,
        command: &PendingUpgrade,
    ) -> Result<(), StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store
                .agents()
                .set_pending_upgrade(id, command)
                .await
                .map(|_| ()),
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .agents()
                .set_pending_upgrade(id, command)
                .await
                .map(|_| ()),
        }
    }

    pub(crate) async fn package(
        &self,
        name: &str,
    ) -> Result<Option<UpgradePackageMeta>, StoreError> {
        self.package_store().await?.find(name).await
    }

    pub(crate) async fn upload_package(
        &self,
        package: NewUpgradePackage,
        body: ObjectStream,
    ) -> Result<UpgradePackageMeta, StoreError> {
        self.package_store().await?.upload(package, body).await
    }

    pub(crate) async fn packages(&self) -> Result<Vec<UpgradePackageMeta>, StoreError> {
        self.package_store().await?.list().await
    }

    pub(crate) async fn delete_package(&self, name: &str) -> Result<bool, StoreError> {
        self.package_store().await?.delete(name).await
    }

    pub(crate) async fn open_package(
        &self,
        name: &str,
    ) -> Result<(UpgradePackageMeta, ObjectStream), StoreError> {
        self.package_store().await?.open(name).await
    }

    pub(crate) async fn package_store(&self) -> Result<UpgradePackageStore, StoreError> {
        let objects = LocalObjectStore::new(self.packages_root.clone());
        match &self.backend {
            Backend::Sqlite(store) => Ok(store.upgrade_package_store(objects)),
            Backend::Postgres(_) => Ok(self.postgres_store().await?.upgrade_package_store(objects)),
        }
    }

    pub(crate) async fn sessions_send(
        &self,
        id: i64,
        message: ChannelMessage,
    ) -> Result<bool, String> {
        self.sessions.send(id, message).await
    }

    pub(crate) async fn sessions_send_and_await(
        &self,
        id: i64,
        message: ChannelMessage,
        kind: AwaitKind,
    ) -> Result<ChannelMessage, AwaitError> {
        self.sessions.send_and_await(id, message, kind).await
    }

    pub(crate) async fn audit(
        &self,
        at: i64,
        actor: &str,
        event: AuditEvent,
        detail: Option<&str>,
    ) -> Result<(), StoreError> {
        match &self.backend {
            Backend::Sqlite(store) => store
                .audit()
                .insert(at, actor, event, None, detail)
                .await
                .map(|_| ()),
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .identity()
                    .audit(at, actor, event.as_str(), None, detail)
                    .await
            }
        }
    }
}

fn validate_name_and_spec(
    name: &str,
    max_concurrency: Option<i32>,
    labels: Option<&[String]>,
) -> Vec<ValidationIssue> {
    let trimmed = name.trim();
    let valid_name = !trimmed.is_empty()
        && trimmed.chars().count() <= 64
        && trimmed
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-'));
    let mut issues = Vec::new();
    if !valid_name {
        issues.push(ValidationIssue {
            path: "name".into(),
            message: "构建机名须为 1-64 位字母数字或 _ . -".into(),
        });
    }
    if max_concurrency.is_some_and(|value| value < 1) {
        issues.push(ValidationIssue {
            path: "max_concurrency".into(),
            message: "并发槽位须 >= 1".into(),
        });
    }
    if let Some(labels) = labels {
        if let Some(label) = labels.iter().find(|label| {
            let Some((raw_key, raw_value)) = label.split_once('=') else {
                return true;
            };
            raw_key.trim().is_empty()
                || raw_value.trim().is_empty()
                || raw_key.chars().any(char::is_whitespace)
        }) {
            issues.push(ValidationIssue {
                path: "custom_labels".into(),
                message: format!("标签须为 key=value 形态且键/值非空：{label:?}"),
            });
        }
    }
    issues
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn application_contract_covers_registration_patch_and_audit() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
        let dir = tempfile::tempdir_in(root).expect("data dir");
        let persistence = SqliteStore::open(dir.path()).await.expect("migration");
        let app = Application::sqlite(
            persistence.clone(),
            dir.path().join("upgrade-packages"),
            std::sync::Arc::new(SessionRegistry::new()),
        );

        let invalid = app
            .create(CreateInput {
                name: "bad/name".into(),
                custom_labels: Some(vec!["missing-equals".into()]),
                max_concurrency: Some(0),
                now: 10,
                actor: "admin".into(),
            })
            .await
            .expect_err("invalid Agent");
        assert!(matches!(invalid, Error::Validation(issues) if issues.len() == 3));

        let created = app
            .create(CreateInput {
                name: "linux-1".into(),
                custom_labels: Some(vec!["region=cn".into()]),
                max_concurrency: Some(2),
                now: 11,
                actor: "admin".into(),
            })
            .await
            .expect("create Agent");
        assert!(created.token.starts_with("sisa_"));
        assert!(created.register_code.starts_with("sisa_reg_"));

        let registered = app
            .register(RegisterInput {
                name: "linux-1".into(),
                register_code: created.register_code,
                now: 12,
            })
            .await
            .expect("register Agent");
        assert!(registered.token.starts_with("sisa_"));

        let updated = app
            .patch(PatchInput {
                name: "linux-1".into(),
                disabled: Some(true),
                max_concurrency: None,
                custom_labels: None,
                actor: "admin".into(),
                now: 13,
            })
            .await
            .expect("patch Agent");
        assert!(updated.disabled);
        assert_eq!(app.list().await.expect("list").len(), 1);
    }
}
