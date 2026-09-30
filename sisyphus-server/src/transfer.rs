//! Artifact and log transfer application seam shared by both HTTP backends.
//! Backend dispatch, publication locks and durable object workflows stay here.

mod artifacts;
mod log_archives;
pub(crate) use artifacts::{Availability, Dependency, Error, SetEntryInput};

use super::{
    management::Application as ManagementApplication, objects::Application as ObjectApplication,
};
use crate::{
    config::{ArtifactTransferLimits, BuildDataBackend},
    events::EventBus,
};
use sisyphus_store::artifacts::deletions::DeletionJob;
use sisyphus_store::artifacts::publication::{
    ArtifactPublication, CompleteUpload, PublicationError, TransferPolicy, UploadGrant,
    UploadTarget,
};
use sisyphus_store::artifacts::repository::{ArtifactMetaEntry, ArtifactSetEntry, ArtifactSetRow};
use sisyphus_store::artifacts::{
    ArtifactMeta, ArtifactMetaRepo, ArtifactState, ByteStream, LocalDiskArtifactStore,
};
use sisyphus_store::execution::{BuildRow, JobRow};
use sisyphus_store::logs::{
    ArchiveIndex, ArchiveStatus, BuildLogStore, LocalLogArchiveStore, LogChunk, LogLocation,
    LogStore,
};
use sisyphus_store::object_store::{ObjectStream, S3Client};
use sisyphus_store::{PostgresStore, SqliteStore, database::StoreError};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// Log channel operations consumed by the shared SSE adapter.
#[async_trait::async_trait]
pub(crate) trait LogSessions: Send + Sync {
    async fn subscribe_log(
        &self,
        agent: i64,
        job: &str,
        attempt: i32,
        from: u64,
    ) -> (
        tokio::sync::broadcast::Receiver<sisyphus_proto::agent::LogBatch>,
        bool,
        Vec<sisyphus_proto::agent::LogBatch>,
    );
    async fn unsubscribe_log(&self, agent: i64, job: &str, attempt: i32);
    async fn request_log_replay(&self, agent: i64, job: &str, attempt: i32, from: u64);
}

#[derive(Debug, Clone)]
enum Backend {
    Sqlite {
        store: SqliteStore,
        logs: BuildLogStore,
        archives: LocalLogArchiveStore,
    },
    Postgres(Arc<tokio::sync::RwLock<Option<PostgresStore>>>),
}

pub(crate) struct Settings {
    pub data_dir: PathBuf,
    pub retention_days: i64,
    pub s3: Option<Arc<S3Client>>,
    pub backend: BuildDataBackend,
    pub limits: ArtifactTransferLimits,
    pub management: ManagementApplication,
}

/// Upload serialization guard; callers do not know its backend.
pub(crate) struct UploadGuard {
    _guard: Box<dyn Send>,
}

#[derive(Clone)]
pub(crate) struct Application {
    backend: Backend,
    data_dir: PathBuf,
    retention_days: i64,
    fallback_backend: BuildDataBackend,
    pub(crate) object_app: ObjectApplication,
    pub(crate) management_app: ManagementApplication,
    artifacts: LocalDiskArtifactStore,
    s3: Option<Arc<S3Client>>,
    artifact_transfer_limits: ArtifactTransferLimits,
    pub(crate) agent_sessions: Arc<dyn LogSessions>,
    pub(crate) bus: EventBus,
}

impl std::fmt::Debug for Application {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransferApplication")
            .finish_non_exhaustive()
    }
}

impl Application {
    pub(crate) fn artifact_repository_backend(
        &self,
    ) -> Option<sisyphus_storage::object_store::S3PublicView> {
        self.s3.as_ref().map(|s3| s3.public_view())
    }

    pub(crate) async fn check_consistency(
        &self,
        deep_hash: bool,
    ) -> Result<sisyphus_store::maintenance::ConsistencyReport, StoreError> {
        let report = self
            .object_app
            .check_consistency(self.artifacts.root(), self.s3.as_deref(), deep_hash)
            .await?;
        crate::metrics::report_consistency(&report);
        Ok(report)
    }
    /// Keep PostgreSQL's persisted replay polling below the HTTP adapter.
    pub(crate) async fn wait_log_update(
        &self,
        rx: &mut tokio::sync::broadcast::Receiver<crate::events::Event>,
    ) -> Result<Option<crate::events::Event>, tokio::sync::broadcast::error::RecvError> {
        match &self.backend {
            Backend::Sqlite { .. } => rx.recv().await.map(Some),
            Backend::Postgres(_) => tokio::select! {
                event = rx.recv() => event.map(Some),
                _ = tokio::time::sleep(std::time::Duration::from_millis(500)) => Ok(None),
            },
        }
    }
    pub(crate) fn sqlite(
        store: SqliteStore,
        logs: BuildLogStore,
        archives: LocalLogArchiveStore,
        sessions: Arc<dyn LogSessions>,
        bus: EventBus,
        settings: Settings,
    ) -> Self {
        let objects = ObjectApplication::sqlite(&store, settings.retention_days);
        Self::assemble(
            Backend::Sqlite {
                store,
                logs,
                archives,
            },
            objects,
            sessions,
            bus,
            settings,
        )
    }
    pub(crate) fn postgres(
        store: Arc<tokio::sync::RwLock<Option<PostgresStore>>>,
        sessions: Arc<dyn LogSessions>,
        bus: EventBus,
        settings: Settings,
    ) -> Self {
        let objects = ObjectApplication::postgres(store.clone(), settings.retention_days);
        Self::assemble(Backend::Postgres(store), objects, sessions, bus, settings)
    }
    fn assemble(
        backend: Backend,
        object_app: ObjectApplication,
        agent_sessions: Arc<dyn LogSessions>,
        bus: EventBus,
        settings: Settings,
    ) -> Self {
        Self {
            backend,
            object_app,
            agent_sessions,
            bus,
            artifacts: LocalDiskArtifactStore::new(
                settings.data_dir.join(crate::config::ARTIFACTS_DIR),
            ),
            data_dir: settings.data_dir,
            retention_days: settings.retention_days,
            fallback_backend: settings.backend,
            s3: settings.s3,
            artifact_transfer_limits: settings.limits,
            management_app: settings.management,
        }
    }
    async fn postgres_store(&self) -> Result<PostgresStore, StoreError> {
        let Backend::Postgres(store) = &self.backend else {
            unreachable!("postgres adapter requested from sqlite")
        };
        store
            .read()
            .await
            .clone()
            .ok_or_else(|| StoreError::Conflict("持久化尚未就绪".into()))
    }

    pub(crate) async fn find_including_pending_for_job(
        &self,
        build: i64,
        job: i64,
        attempt: i32,
        name: &str,
    ) -> Result<Option<ArtifactMeta>, StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .artifact_metadata(self.retention_days)
                    .find_including_pending_for_job(build, job, attempt, name)
                    .await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .artifacts(self.retention_days)
                    .find_including_pending_for_job(build, job, attempt, name)
                    .await
            }
        }
    }

    pub(crate) async fn find_for_job(
        &self,
        build: i64,
        job: i64,
        attempt: i32,
        name: &str,
    ) -> Result<Option<ArtifactMeta>, StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .artifact_metadata(self.retention_days)
                    .find_for_job(build, job, attempt, name)
                    .await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .artifacts(self.retention_days)
                    .find_for_job(build, job, attempt, name)
                    .await
            }
        }
    }

    pub(crate) async fn create_set(
        &self,
        build: i64,
        job: i64,
        attempt: i32,
        name: &str,
        entries: &[ArtifactSetEntry],
    ) -> Result<(ArtifactSetRow, Vec<ArtifactSetEntry>), StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .artifact_metadata(self.retention_days)
                    .create_set(build, job, attempt, name, entries)
                    .await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .artifacts(self.retention_days)
                    .create_set(build, job, attempt, name, entries)
                    .await
            }
        }
    }

    pub(crate) async fn set(&self, id: i64) -> Result<Option<ArtifactSetRow>, StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                store.artifact_metadata(self.retention_days).set(id).await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .artifacts(self.retention_days)
                    .set(id)
                    .await
            }
        }
    }

    pub(crate) async fn publish_set(&self, id: i64) -> Result<(), StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .artifact_metadata(self.retention_days)
                    .publish_set(id)
                    .await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .artifacts(self.retention_days)
                    .publish_set(id)
                    .await
            }
        }
    }

    pub(crate) async fn list_sets(&self, build: i64) -> Result<Vec<ArtifactSetRow>, StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .artifact_metadata(self.retention_days)
                    .list_sets(build)
                    .await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .artifacts(self.retention_days)
                    .list_sets(build)
                    .await
            }
        }
    }

    pub(crate) async fn set_entries(&self, id: i64) -> Result<Vec<ArtifactSetEntry>, StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .artifact_metadata(self.retention_days)
                    .set_entries(id)
                    .await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .artifacts(self.retention_days)
                    .set_entries(id)
                    .await
            }
        }
    }

    pub(crate) async fn find(
        &self,
        build: i64,
        name: &str,
    ) -> Result<Option<ArtifactMeta>, StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .artifact_metadata(self.retention_days)
                    .find(build, name)
                    .await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .artifacts(self.retention_days)
                    .find(build, name)
                    .await
            }
        }
    }

    pub(crate) async fn pending_set_file(
        &self,
        build: i64,
        job: i64,
        attempt: i32,
        name: &str,
    ) -> Result<Option<ArtifactSetEntry>, StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .artifact_metadata(self.retention_days)
                    .pending_set_file(build, job, attempt, name)
                    .await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .artifacts(self.retention_days)
                    .pending_set_file(build, job, attempt, name)
                    .await
            }
        }
    }

    pub(crate) async fn list_with_created_at(
        &self,
        build: i64,
    ) -> Result<Vec<ArtifactMetaEntry>, StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .artifact_metadata(self.retention_days)
                    .list_with_created_at(build)
                    .await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .artifacts(self.retention_days)
                    .list_with_created_at(build)
                    .await
            }
        }
    }

    pub(crate) async fn set_state_for_job(
        &self,
        build: i64,
        job: i64,
        attempt: i32,
        name: &str,
        state: ArtifactState,
    ) -> Result<(), StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .artifact_metadata(self.retention_days)
                    .set_state_for_job(build, job, attempt, name, state)
                    .await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .artifacts(self.retention_days)
                    .set_state_for_job(build, job, attempt, name, state)
                    .await
            }
        }
    }

    pub(crate) async fn set_state(
        &self,
        build: i64,
        name: &str,
        state: ArtifactState,
    ) -> Result<(), StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .artifact_metadata(self.retention_days)
                    .set_state(build, name, state)
                    .await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .artifacts(self.retention_days)
                    .set_state(build, name, state)
                    .await
            }
        }
    }

    pub(crate) async fn list_by_build(&self, build: i64) -> Result<Vec<ArtifactMeta>, StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .artifact_metadata(self.retention_days)
                    .list_by_build(build)
                    .await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .artifacts(self.retention_days)
                    .list_by_build(build)
                    .await
            }
        }
    }

    pub(crate) async fn set_by_name(
        &self,
        job: i64,
        attempt: i32,
        name: &str,
    ) -> Result<Option<ArtifactSetRow>, StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .artifact_metadata(self.retention_days)
                    .set_by_name(job, attempt, name)
                    .await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .artifacts(self.retention_days)
                    .set_by_name(job, attempt, name)
                    .await
            }
        }
    }

    pub(crate) async fn other_upload_bytes(
        &self,
        job: i64,
        attempt: i32,
        name: &str,
    ) -> Result<u64, StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .artifact_metadata(self.retention_days)
                    .other_upload_bytes(job, attempt, name)
                    .await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .artifacts(self.retention_days)
                    .other_upload_bytes(job, attempt, name)
                    .await
            }
        }
    }

    pub(crate) async fn archive_status(
        &self,
        job: i64,
        attempt: i32,
    ) -> Result<Option<ArchiveStatus>, StoreError> {
        match &self.backend {
            Backend::Sqlite { archives, .. } => archives.status(job, attempt).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .log_archives(&self.data_dir)
                    .with_s3(self.s3.clone())
                    .status(job, attempt)
                    .await
            }
        }
    }

    pub(crate) async fn archive_backlog(
        &self,
        agent: Option<&str>,
        offset: u32,
    ) -> Result<Vec<ArchiveStatus>, StoreError> {
        match &self.backend {
            Backend::Sqlite { archives, .. } => archives.backlog(agent, offset).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .log_archives(&self.data_dir)
                    .with_s3(self.s3.clone())
                    .backlog(agent, offset)
                    .await
            }
        }
    }

    pub(crate) async fn archive_record_execution_end(
        &self,
        job: i64,
        attempt: i32,
        finished: Option<i64>,
    ) -> Result<(), StoreError> {
        match &self.backend {
            Backend::Sqlite { archives, .. } => {
                archives.record_execution_end(job, attempt, finished).await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .log_archives(&self.data_dir)
                    .with_s3(self.s3.clone())
                    .record_execution_end(job, attempt, finished)
                    .await
            }
        }
    }

    pub(crate) async fn archive_record_local_summary(
        &self,
        job: i64,
        attempt: i32,
        index: &ArchiveIndex,
    ) -> Result<(), StoreError> {
        match &self.backend {
            Backend::Sqlite { archives, .. } => {
                archives.record_local_summary(job, attempt, index).await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .log_archives(&self.data_dir)
                    .with_s3(self.s3.clone())
                    .record_local_summary(job, attempt, index)
                    .await
            }
        }
    }

    pub(crate) async fn archive_grant_s3(
        &self,
        job: i64,
        attempt: i32,
        prefix: &str,
        index: &ArchiveIndex,
    ) -> Result<Option<String>, StoreError> {
        match &self.backend {
            Backend::Sqlite { archives, .. } => {
                archives.grant_s3(job, attempt, prefix, index).await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .log_archives(&self.data_dir)
                    .with_s3(self.s3.clone())
                    .grant_s3(job, attempt, prefix, index)
                    .await
            }
        }
    }

    pub(crate) async fn archive_publish_s3(
        &self,
        job: i64,
        attempt: i32,
        copy_limit: u64,
        part_size: u64,
    ) -> Result<(), StoreError> {
        match &self.backend {
            Backend::Sqlite { archives, .. } => {
                archives
                    .publish_s3(job, attempt, copy_limit, part_size)
                    .await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .log_archives(&self.data_dir)
                    .with_s3(self.s3.clone())
                    .publish_s3(job, attempt, copy_limit, part_size)
                    .await
            }
        }
    }

    pub(crate) async fn archive_mark_pending(
        &self,
        job: i64,
        attempt: i32,
    ) -> Result<(), StoreError> {
        match &self.backend {
            Backend::Sqlite { archives, .. } => archives.mark_pending(job, attempt).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .log_archives(&self.data_dir)
                    .with_s3(self.s3.clone())
                    .mark_pending(job, attempt)
                    .await
            }
        }
    }

    pub(crate) async fn archive_publish(
        &self,
        job: i64,
        attempt: i32,
        temp: &Path,
        size: u64,
        sha: &str,
        index: &ArchiveIndex,
    ) -> Result<(), StoreError> {
        match &self.backend {
            Backend::Sqlite { archives, .. } => {
                archives.publish(job, attempt, temp, size, sha, index).await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .log_archives(&self.data_dir)
                    .with_s3(self.s3.clone())
                    .publish(job, attempt, temp, size, sha, index)
                    .await
            }
        }
    }

    pub(crate) async fn archive_stream_plain(
        &self,
        job: i64,
        attempt: i32,
    ) -> Result<Option<ObjectStream>, StoreError> {
        match &self.backend {
            Backend::Sqlite { archives, .. } => archives.stream_plain(job, attempt).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .log_archives(&self.data_dir)
                    .with_s3(self.s3.clone())
                    .stream_plain(job, attempt)
                    .await
            }
        }
    }

    pub(crate) async fn get_job(&self, id: i64) -> Result<Option<JobRow>, StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => store.jobs().get(id).await,
            Backend::Postgres(_) => self.postgres_store().await?.execution().job(id).await,
        }
    }

    /// Agent object access hides both foreign jobs and projects being deleted.
    pub(crate) async fn agent_job(
        &self,
        agent: i64,
        id: i64,
    ) -> Result<Option<JobRow>, StoreError> {
        let Some(job) = self
            .get_job(id)
            .await?
            .filter(|job| job.agent_id == Some(agent))
        else {
            return Ok(None);
        };
        if !self.build_project_active(job.build_id).await? {
            return Ok(None);
        }
        Ok(Some(job))
    }

    pub(crate) async fn list_jobs(&self, build: i64) -> Result<Vec<JobRow>, StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => store.jobs().list_by_build(build).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .execution()
                    .jobs_by_build(build)
                    .await
            }
        }
    }

    pub(crate) async fn get_build(&self, id: i64) -> Result<Option<BuildRow>, StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => store.builds().get(id).await,
            Backend::Postgres(_) => self.postgres_store().await?.execution().build(id).await,
        }
    }

    pub(crate) async fn build_by_number(
        &self,
        project: i64,
        pipeline: &str,
        number: i64,
    ) -> Result<Option<BuildRow>, StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .builds()
                    .get_by_number(project, pipeline, number)
                    .await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .execution()
                    .build_by_number(project, pipeline, number)
                    .await
            }
        }
    }

    pub(crate) async fn build_project_active(&self, build: i64) -> Result<bool, StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => store.build_project_active(build).await,
            Backend::Postgres(_) => {
                let store = self.postgres_store().await?;
                let Some(build) = store.execution().build(build).await? else {
                    return Ok(false);
                };
                Ok(store
                    .business_management()
                    .get_project_by_id(build.project_id)
                    .await?
                    .is_some())
            }
        }
    }

    pub(crate) async fn mark_log_archive_lost(
        &self,
        job: i64,
        attempt: i32,
        reason: &str,
        actor: &str,
    ) -> Result<(), StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .mark_log_archive_lost(job, attempt, reason, actor)
                    .await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .mark_log_archive_lost(job, attempt, reason, actor)
                    .await
            }
        }
    }

    pub(crate) async fn cleanup_lost_archives(&self) -> Result<(), StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => store.cleanup_lost_archives(self.s3.as_deref()).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .cleanup_lost_archives(self.s3.as_deref())
                    .await
            }
        }
    }

    pub(crate) async fn enqueue_build(
        &self,
        project: i64,
        build: i64,
        actor: &str,
    ) -> Result<DeletionJob, StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                store.deletions().enqueue_build(project, build, actor).await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .deletions()
                    .enqueue_build(project, build, actor)
                    .await
            }
        }
    }

    pub(crate) async fn enqueue_set(
        &self,
        project: i64,
        build: i64,
        set: i64,
        actor: &str,
    ) -> Result<DeletionJob, StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .deletions()
                    .enqueue_set(project, build, set, actor)
                    .await
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .deletions()
                    .enqueue_set(project, build, set, actor)
                    .await
            }
        }
    }

    pub(crate) fn archive_root(&self) -> PathBuf {
        self.data_dir.join("log-archives")
    }

    pub(crate) async fn build_data_backend(&self, id: i64) -> Result<BuildDataBackend, StoreError> {
        let build = self
            .get_build(id)
            .await?
            .ok_or_else(|| StoreError::NotFound("构建不存在".into()))?;
        Ok(build.data_backend.unwrap_or(self.fallback_backend))
    }

    pub(crate) async fn agent_by_hash(
        &self,
        hash: &str,
    ) -> Result<Option<sisyphus_store::agents::AgentRow>, StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => store.agents().find_active_by_hash(hash).await,
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .agents()
                    .agent_by_token(hash)
                    .await
            }
        }
    }

    pub(crate) async fn read_logs(
        &self,
        loc: LogLocation,
        from: u64,
    ) -> Result<Vec<LogChunk>, StoreError> {
        match &self.backend {
            Backend::Sqlite { logs, .. } => logs.read_from(loc, from).await,
            Backend::Postgres(_) => {
                let store = self.postgres_store().await?;
                store
                    .log_chunks()
                    .with_archive(store.log_archives(&self.data_dir).with_s3(self.s3.clone()))
                    .read_from(loc, from)
                    .await
            }
        }
    }

    pub(crate) async fn delete_build_data(&self, build: i64) -> Result<(), StoreError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .delete_build_data(self.artifacts.root(), build, self.s3.as_deref())
                    .await?;
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .delete_build_data(self.artifacts.root(), build, self.s3.as_deref())
                    .await?;
            }
        }
        Ok(())
    }

    pub(crate) async fn lock_artifact_upload(&self, build: i64) -> Result<UploadGuard, StoreError> {
        let guard: Box<dyn Send> = match &self.backend {
            Backend::Sqlite { store, .. } => Box::new(store.lock_artifact_upload(build).await),
            Backend::Postgres(_) => Box::new(
                self.postgres_store()
                    .await?
                    .artifacts(self.retention_days)
                    .lock_build_writes(build)
                    .await?,
            ),
        };
        Ok(UploadGuard { _guard: guard })
    }

    pub(crate) async fn upload_local(
        &self,
        target: &UploadTarget<'_>,
        content: ByteStream,
        expected: Option<(u64, &str)>,
    ) -> Result<ArtifactMeta, PublicationError> {
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                ArtifactPublication::new(&store.artifact_metadata(self.retention_days))
                    .upload_local(&self.artifacts, target, content, expected)
                    .await
            }
            Backend::Postgres(_) => {
                ArtifactPublication::new(
                    &self.postgres_store().await?.artifacts(self.retention_days),
                )
                .upload_local(&self.artifacts, target, content, expected)
                .await
            }
        }
    }

    pub(crate) async fn grant(
        &self,
        target: &UploadTarget<'_>,
        size: u64,
        policy: TransferPolicy,
        seconds: i64,
    ) -> Result<UploadGrant, PublicationError> {
        let s3 = self
            .s3
            .as_deref()
            .ok_or_else(|| PublicationError::Conflict("S3 未配置".into()))?;
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                ArtifactPublication::new(&store.artifact_metadata(self.retention_days))
                    .grant(s3, s3.prefix(), target, size, policy, seconds)
                    .await
            }
            Backend::Postgres(_) => {
                ArtifactPublication::new(
                    &self.postgres_store().await?.artifacts(self.retention_days),
                )
                .grant(s3, s3.prefix(), target, size, policy, seconds)
                .await
            }
        }
    }

    pub(crate) async fn complete(
        &self,
        target: &UploadTarget<'_>,
        input: CompleteUpload<'_>,
        policy: TransferPolicy,
    ) -> Result<(ArtifactMeta, bool), PublicationError> {
        let s3 = self
            .s3
            .as_deref()
            .ok_or_else(|| PublicationError::Conflict("S3 未配置".into()))?;
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                ArtifactPublication::new(&store.artifact_metadata(self.retention_days))
                    .complete(s3, s3.prefix(), target, input, policy)
                    .await
            }
            Backend::Postgres(_) => {
                ArtifactPublication::new(
                    &self.postgres_store().await?.artifacts(self.retention_days),
                )
                .complete(s3, s3.prefix(), target, input, policy)
                .await
            }
        }
    }

    pub(crate) async fn cleanup_expired(&self) -> Result<(), PublicationError> {
        let Some(s3) = self.s3.as_deref() else {
            return Ok(());
        };
        match &self.backend {
            Backend::Sqlite { store, .. } => {
                ArtifactPublication::new(&store.artifact_metadata(self.retention_days))
                    .cleanup_expired(s3)
                    .await
            }
            Backend::Postgres(_) => {
                ArtifactPublication::new(
                    &self.postgres_store().await?.artifacts(self.retention_days),
                )
                .cleanup_expired(s3)
                .await
            }
        }
    }
}
