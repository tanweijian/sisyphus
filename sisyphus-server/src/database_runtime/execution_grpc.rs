//! PostgreSQL Agent channel and persisted scheduler loop.

use std::{collections::HashMap, sync::Arc, time::Duration};

use sisyphus_proto::{
    agent::{
        CancelBuild, ChannelMessage, Handshake,
        agent_channel_server::{AgentChannel, AgentChannelServer},
        channel_message::Kind,
    },
    version,
};
use sisyphus_storage::{
    agents::registry::AgentVersion,
    database::now_ms,
    execution::jobs::{DependencyState, JobStatus},
    postgres::execution::ExecutionStore,
};
use tokio::sync::{RwLock, mpsc};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status, Streaming};

use super::{Runtime, postgres_engine::PgEngine};
use crate::{
    auth::token_hash,
    engine::ResolvedJobSpec,
    grpc::{
        HEARTBEAT_TIMEOUT_MS, disk_usage_json, job_spec_message, map_job_phase, map_upgrade_phase,
        system_labels_from_metadata,
    },
};

/// Active channels are a delivery cache; their authoritative state is in PostgreSQL.
type Outbound = mpsc::Sender<Result<ChannelMessage, Status>>;

#[derive(Clone, Default)]
pub(super) struct PgSessions {
    channels: Arc<RwLock<HashMap<i64, Outbound>>>,
}

impl PgSessions {
    pub(super) async fn send(&self, agent_id: i64, message: ChannelMessage) -> bool {
        let sender = self.channels.read().await.get(&agent_id).cloned();
        match sender {
            Some(sender) => sender.send(Ok(message)).await.is_ok(),
            None => false,
        }
    }

    async fn register(&self, agent_id: i64, sender: Outbound) {
        self.channels.write().await.insert(agent_id, sender);
    }

    async fn unregister(&self, agent_id: i64, sender: &Outbound) {
        let mut channels = self.channels.write().await;
        if channels
            .get(&agent_id)
            .is_some_and(|current| current.same_channel(sender))
        {
            channels.remove(&agent_id);
        }
    }

    async fn is_current(&self, agent_id: i64, sender: &Outbound) -> bool {
        self.channels
            .read()
            .await
            .get(&agent_id)
            .is_some_and(|current| current.same_channel(sender))
    }
}

pub(super) struct PgAgentChannel {
    runtime: Runtime,
    sessions: PgSessions,
}

impl PgAgentChannel {
    pub(super) fn service(runtime: Runtime, sessions: PgSessions) -> AgentChannelServer<Self> {
        AgentChannelServer::new(Self { runtime, sessions })
    }
}

#[tonic::async_trait]
impl AgentChannel for PgAgentChannel {
    type ConnectStream = ReceiverStream<Result<ChannelMessage, Status>>;

    async fn connect(
        &self,
        request: Request<Streaming<ChannelMessage>>,
    ) -> Result<Response<Self::ConnectStream>, Status> {
        let auth = request
            .metadata()
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| {
                value
                    .strip_prefix("Bearer ")
                    .or_else(|| value.strip_prefix("bearer "))
            })
            .filter(|value| value.starts_with("sisa_"))
            .ok_or_else(|| Status::unauthenticated("Agent token 无效"))?;
        let hash = token_hash(auth);
        let labels = system_labels_from_metadata(request.metadata());
        let mut inbound = request.into_inner();
        let first = inbound
            .message()
            .await
            .map_err(|error| Status::internal(error.to_string()))?
            .ok_or_else(|| Status::invalid_argument("首帧必须是握手"))?;
        let Some(Kind::Handshake(handshake)) = first.kind else {
            return Err(Status::invalid_argument("首帧必须是握手"));
        };
        let version = handshake
            .agent_version
            .ok_or_else(|| Status::invalid_argument("握手缺版本"))?;
        if version::peer_too_new(&version, &version::VERSION) {
            return Err(Status::failed_precondition("Agent 版本过新"));
        }
        let store = self
            .runtime
            .postgres
            .read()
            .await
            .clone()
            .ok_or_else(|| Status::unavailable("PostgreSQL Setup 尚未完成"))?;
        if store
            .setup_needed()
            .await
            .map_err(|error| Status::internal(error.to_string()))?
        {
            return Err(Status::unavailable("PostgreSQL Setup 尚未完成"));
        }
        let execution = store.execution();
        let agent = execution
            .agent_by_token(&hash)
            .await
            .map_err(|error| Status::internal(error.to_string()))?
            .ok_or_else(|| Status::unauthenticated("Agent token 无效或已停用"))?;
        execution
            .mark_agent_online(agent.id, &labels, None, now_ms())
            .await
            .map_err(|error| Status::internal(error.to_string()))?;
        let current = AgentVersion::from_proto(&version);
        execution
            .set_agent_version(agent.id, &current)
            .await
            .map_err(|error| Status::internal(error.to_string()))?;
        if agent
            .agent_version()
            .ok()
            .flatten()
            .is_some_and(|previous| previous != current)
            || agent.upgrade_phase.as_deref() == Some("restarting")
        {
            execution
                .clear_upgrade_state(agent.id)
                .await
                .map_err(|error| Status::internal(error.to_string()))?;
            execution
                .clear_pending_upgrade(agent.id)
                .await
                .map_err(|error| Status::internal(error.to_string()))?;
        }
        let (tx, rx) = mpsc::channel(64);
        self.sessions.register(agent.id, tx.clone()).await;
        let _ = tx
            .send(Ok(ChannelMessage {
                kind: Some(Kind::Handshake(Handshake {
                    agent_version: Some(version::VERSION),
                    agent_name: "sisyphus-server".into(),
                })),
            }))
            .await;
        // Only still-pending commands are sent on reconnection.
        if let Ok(Some(command)) = execution.pending_upgrade_for(agent.id).await {
            let _ = self
                .sessions
                .send(
                    agent.id,
                    ChannelMessage {
                        kind: Some(Kind::Upgrade(command.to_upgrade_command())),
                    },
                )
                .await;
        }
        for job in execution
            .pending_cancels(Some(agent.id), None)
            .await
            .map_err(|error| Status::internal(error.to_string()))?
        {
            let _ = self.sessions.send(agent.id, cancel_message(&job)).await;
        }
        let sessions = self.sessions.clone();
        let engine = PgEngine::new(store, self.runtime.config.master_key_path.clone());
        tokio::spawn(async move {
            session_loop(
                Session {
                    execution,
                    engine,
                    sessions,
                    agent_id: agent.id,
                    hash,
                    labels,
                    tx,
                },
                inbound,
            )
            .await;
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}

fn cancel_message(job: &sisyphus_storage::execution::jobs::JobRow) -> ChannelMessage {
    ChannelMessage {
        kind: Some(Kind::Cancel(CancelBuild {
            build_id: job.build_id.to_string(),
            job_id: job.id.to_string(),
        })),
    }
}

struct Session {
    execution: ExecutionStore,
    engine: PgEngine,
    sessions: PgSessions,
    agent_id: i64,
    hash: String,
    labels: String,
    tx: Outbound,
}

async fn session_loop(session: Session, mut inbound: Streaming<ChannelMessage>) {
    let Session {
        execution,
        engine,
        sessions,
        agent_id,
        hash,
        labels,
        tx,
    } = session;
    while let Ok(Some(message)) = inbound.message().await {
        if !sessions.is_current(agent_id, &tx).await {
            break;
        }
        // A disabled Agent is rejected on its next frame, including non-heartbeat frames.
        if !matches!(execution.agent_by_token(&hash).await, Ok(Some(_))) {
            break;
        }
        match message.kind {
            Some(Kind::Heartbeat(beat)) => {
                let disk = beat.disk.map(disk_usage_json);
                if !matches!(
                    execution
                        .agent_heartbeat(agent_id, &labels, disk.as_deref(), now_ms())
                        .await,
                    Ok(true)
                ) {
                    break;
                }
                if let Some(usage) = beat.log_buffer {
                    let report = sisyphus_storage::logs::agent_log_buffers::LogBufferReport {
                        bytes: usage.bytes.min(i64::MAX as u64) as i64,
                        capacity_bytes: usage.capacity_bytes.min(i64::MAX as u64) as i64,
                        pending_archives: usage.pending_archives.min(i64::MAX as u64) as i64,
                        pressured: usage.pressured
                            || usage.capacity_bytes == 0
                            || (usage.bytes as u128) * 10 >= (usage.capacity_bytes as u128) * 9,
                        last_error: (!usage.last_error.is_empty()).then_some(usage.last_error),
                        reported_at: now_ms(),
                    };
                    if let Err(error) = execution.report_agent_log_buffer(agent_id, &report).await {
                        tracing::warn!(agent_id, %error, "PostgreSQL log buffer report failed");
                    }
                }
            }
            Some(Kind::JobAck(ack)) if !ack.accepted => {
                if let Ok(id) = ack.job_id.parse()
                    && let Ok(Some(job)) = execution.job(id).await
                    && job.agent_id == Some(agent_id)
                {
                    let _ = execution.revert_job_to_queued(id, agent_id).await;
                }
            }
            Some(Kind::JobStatus(status)) => {
                let Ok(id) = status.job_id.parse() else {
                    continue;
                };
                let Some(phase) = map_job_phase(status.phase) else {
                    continue;
                };
                let Ok(Some(job)) = execution.job(id).await else {
                    continue;
                };
                if job.agent_id != Some(agent_id) {
                    continue;
                }
                match execution
                    .transition_job(
                        id,
                        phase,
                        status.exit_code,
                        Some(&status.detail),
                        now_ms(),
                        Some(agent_id),
                    )
                    .await
                {
                    Ok(true) if phase.is_terminal() => {
                        if let Ok(Some(fresh)) = execution.job(id).await
                            && let Err(error) = engine.on_job_terminal(&fresh).await
                        {
                            tracing::warn!(job_id=id, %error, "PostgreSQL terminal progression failed");
                        }
                    }
                    Err(error) => tracing::warn!(job_id=id, %error, "PostgreSQL job status failed"),
                    _ => {}
                }
            }
            Some(Kind::JobReported(reported)) => {
                let reported: std::collections::HashSet<_> = reported.job_ids.into_iter().collect();
                if let Ok(jobs) = execution.in_flight_jobs_by_agent(agent_id).await {
                    for job in jobs {
                        if reported.contains(&job.id.to_string()) {
                            if job.status == JobStatus::Unknown {
                                let _ = execution
                                    .transition_job(
                                        job.id,
                                        JobStatus::Running,
                                        None,
                                        None,
                                        now_ms(),
                                        Some(agent_id),
                                    )
                                    .await;
                            }
                        } else if execution
                            .transition_job(
                                job.id,
                                JobStatus::Aborted,
                                None,
                                Some("Agent 重启丢失任务"),
                                now_ms(),
                                Some(agent_id),
                            )
                            .await
                            .unwrap_or(false)
                            && let Ok(Some(fresh)) = execution.job(job.id).await
                        {
                            let _ = engine.on_job_terminal(&fresh).await;
                        }
                    }
                }
                if let Ok(jobs) = execution.pending_cancels(Some(agent_id), None).await {
                    for job in jobs {
                        let _ = sessions.send(agent_id, cancel_message(&job)).await;
                    }
                }
            }
            Some(Kind::UpgradeStatus(status)) => {
                let _ = execution.clear_pending_upgrade(agent_id).await;
                if let Some(phase) = map_upgrade_phase(status.phase) {
                    let error = (!status.error.is_empty()).then_some(status.error.as_str());
                    let _ = execution.set_upgrade_status(agent_id, phase, error).await;
                } else {
                    let _ = execution.clear_upgrade_state(agent_id).await;
                }
            }
            _ => {}
        }
    }
    sessions.unregister(agent_id, &tx).await;
}

/// One process owns the database lock; this loop reconstructs work from rows.
pub(super) async fn scheduler_loop(runtime: Runtime, sessions: PgSessions) {
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticker.tick().await;
        let Some(store) = runtime.postgres.read().await.clone() else {
            continue;
        };
        if store.setup_needed().await.unwrap_or(true) {
            continue;
        }
        let execution = store.execution();
        let engine = PgEngine::new(store, runtime.config.master_key_path.clone());
        let orphan_grace_ms = runtime.config.orphan_grace_minutes.saturating_mul(60_000);
        if let Err(error) = scheduler_pass(&execution, &engine, &sessions, orphan_grace_ms).await {
            tracing::warn!(%error, "PostgreSQL scheduler pass failed");
        }
    }
}

pub(super) async fn scheduler_pass(
    execution: &ExecutionStore,
    engine: &PgEngine,
    sessions: &PgSessions,
    orphan_grace_ms: i64,
) -> Result<(), sisyphus_storage::database::StoreError> {
    let at = now_ms();
    for agent in execution.online_agents().await? {
        if at - agent.last_seen_at.unwrap_or(0) >= HEARTBEAT_TIMEOUT_MS {
            execution.mark_agent_offline(agent.id, at).await?;
            execution.agent_offline_to_unknown(agent.id, at).await?;
        }
    }
    for build in execution.non_terminal_builds().await? {
        engine.drive(build.id).await?;
    }
    for job in execution.pending_jobs().await? {
        match execution.artifact_dependency_state(&job).await? {
            DependencyState::Ready => {}
            DependencyState::Pending => {
                execution
                    .set_job_waiting(job.id, Some("等待依赖产物"))
                    .await?;
                continue;
            }
            DependencyState::Failed(reason) => {
                if execution
                    .transition_job(job.id, JobStatus::Failed, None, Some(&reason), at, None)
                    .await?
                    && let Some(fresh) = execution.job(job.id).await?
                {
                    engine.on_job_terminal(&fresh).await?;
                }
                continue;
            }
        }
        let required: Vec<String> = serde_json::from_str(&job.labels)
            .map_err(sisyphus_storage::database::StoreError::DefinitionJson)?;
        let candidates = execution.match_agents(job.agent_id, &required).await?;
        if candidates.is_empty() {
            execution
                .set_job_waiting(job.id, Some("无匹配 Agent 或空闲槽位"))
                .await?;
        }
        for agent_id in candidates {
            if !execution.dispatch_job(job.id, agent_id, at).await? {
                continue;
            }
            let fresh = execution.job(job.id).await?.expect("dispatched job exists");
            let spec: ResolvedJobSpec =
                serde_json::from_str(fresh.spec_json.as_deref().expect("pending spec"))
                    .map_err(sisyphus_storage::database::StoreError::DefinitionJson)?;
            let message = ChannelMessage {
                kind: Some(Kind::JobSpec(Box::new(job_spec_message(&fresh, &spec)))),
            };
            if !sessions.send(agent_id, message).await {
                execution.revert_job_to_queued(job.id, agent_id).await?;
                continue;
            }
            break;
        }
    }
    for job in execution.timeout_jobs(at).await? {
        if execution
            .transition_job(
                job.id,
                JobStatus::Timeout,
                None,
                Some("任务超时"),
                at,
                job.agent_id,
            )
            .await?
        {
            if let Some(agent_id) = job.agent_id {
                let _ = sessions.send(agent_id, cancel_message(&job)).await;
            }
            if let Some(fresh) = execution.job(job.id).await? {
                engine.on_job_terminal(&fresh).await?;
            }
        }
    }
    for job in execution.unknown_jobs().await? {
        if at - job.unknown_at.unwrap_or(at) >= orphan_grace_ms
            && execution.mark_orphan_failed(job.id, at).await?
            && let Some(fresh) = execution.job(job.id).await?
        {
            engine.on_job_terminal(&fresh).await?;
        }
    }
    Ok(())
}
