//! SQLite 专有的连接池消费与跨仓储查询。

use std::{path::Path, sync::Arc};

use sqlx::SqlitePool;
use sqlx::migrate::Migrator;

use crate::{
    artifacts::ArtifactMetadataRepo,
    database::StoreError,
    legacy_projects::repository::Project,
    logs::{
        BuildLogStore, LocalLogArchiveStore,
        agent_log_buffers::{self, LogBufferReport},
    },
    maintenance::{cleanup, consistency},
    object_store::S3Client,
    snapshot::{self, RecentBuild, Snapshot},
};

/// 单个 SQLite 后端持有的池。业务调用方只通过 `StoreBundle` 使用这些能力。
#[derive(Debug, Clone)]
pub(crate) struct SqliteAdapter {
    pool: SqlitePool,
}

impl SqliteAdapter {
    pub(crate) async fn open(data_dir: &Path, migrations: &Migrator) -> Result<Self, StoreError> {
        Ok(Self::from_pool(
            sisyphus_storage::sqlite::bootstrap_with_migrations(data_dir, migrations).await?,
        ))
    }

    pub(crate) fn from_pool(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub(crate) fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub(crate) async fn latest_agent_log_buffer(
        &self,
        agent_id: i64,
    ) -> Result<Option<LogBufferReport>, StoreError> {
        agent_log_buffers::latest(&self.pool, agent_id).await
    }

    pub(crate) async fn report_agent_log_buffer(
        &self,
        agent_id: i64,
        report: &LogBufferReport,
    ) -> Result<(), StoreError> {
        agent_log_buffers::report(&self.pool, agent_id, report).await
    }

    pub(crate) async fn snapshot(
        &self,
        agents: snapshot::AgentStats,
    ) -> Result<Snapshot, StoreError> {
        let log_bytes = crate::logs::chunks::legacy_chunk_bytes(&self.pool).await?;
        snapshot::compute(&self.pool, agents, log_bytes).await
    }

    pub(crate) async fn recent_builds(
        &self,
        visible: &[Project],
        limit: usize,
    ) -> Result<Vec<RecentBuild>, StoreError> {
        snapshot::recent_builds(&self.pool, visible, limit).await
    }

    pub(crate) async fn build_project_active(&self, build_id: i64) -> Result<bool, StoreError> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM builds b JOIN projects p ON p.id = b.project_id \
             WHERE b.id = ? AND p.lifecycle = 'active')",
        )
        .bind(build_id)
        .fetch_one(&self.pool)
        .await?)
    }

    pub(crate) async fn check_consistency(
        &self,
        artifacts_root: &Path,
        s3: Option<&S3Client>,
        deep_hash: bool,
    ) -> Result<consistency::ConsistencyReport, StoreError> {
        consistency::run(&self.pool, artifacts_root, s3, deep_hash).await
    }

    pub(crate) async fn delete_build_data(
        &self,
        artifacts_root: &Path,
        build_id: i64,
        s3: Option<&S3Client>,
    ) -> Result<cleanup::CleanupReport, StoreError> {
        cleanup::delete_build_data_with_s3(&self.pool, artifacts_root, build_id, s3).await
    }

    pub(crate) async fn cleanup_lost_archives(
        &self,
        s3: Option<&S3Client>,
    ) -> Result<(), StoreError> {
        cleanup::cleanup_lost_archives(&self.pool, s3).await
    }

    pub(crate) async fn run_daily_cleanup(
        &self,
        artifacts_root: std::path::PathBuf,
        retention_days: i64,
        log_retention_days: i64,
        s3: Option<Arc<S3Client>>,
    ) {
        cleanup::run_daily_cleanup_with_log_retention(
            self.pool.clone(),
            artifacts_root,
            retention_days,
            log_retention_days,
            s3,
        )
        .await;
    }

    pub(crate) async fn open_log_stores(
        &self,
        data_dir: &Path,
    ) -> Result<(BuildLogStore, LocalLogArchiveStore), StoreError> {
        let archives = LocalLogArchiveStore::new(self.pool.clone(), data_dir.join("log-archives"));
        let logs = BuildLogStore::open(&self.pool)
            .await?
            .with_archive(archives.clone());
        Ok((logs, archives))
    }

    pub(crate) fn artifact_metadata(&self, retention_days: i64) -> ArtifactMetadataRepo {
        ArtifactMetadataRepo::new(self.pool.clone(), retention_days)
    }
}
