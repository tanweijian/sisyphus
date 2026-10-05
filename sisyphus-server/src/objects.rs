//! Shared build-data application capabilities.
//!
//! The HTTP adapters for SQLite and PostgreSQL keep their own authentication and
//! response types, but object metadata operations are selected here.  This
//! keeps backend-specific SQL out of the repository browser, deletion queue and
//! consistency endpoints while preserving each runtime's state type.

use std::path::Path;
use std::sync::Arc;

use sisyphus_store::artifacts::{
    ArtifactMetadataRepo,
    deletions::{ClaimedDeletion, DeletionJob, DeletionRepo, PendingArtifactObject},
    postgres::MultipartUploadRow,
    repository::{ArtifactRepositoryFilter, ArtifactRepositoryItemRow},
};
use sisyphus_store::database::StoreError;
use sisyphus_store::maintenance::ConsistencyReport;
use sisyphus_store::object_store::S3Client;
use sisyphus_store::{PostgresStore, SqliteStore};

/// Backend-neutral object operations used by both HTTP runtimes.
#[derive(Clone)]
pub(crate) enum Application {
    Sqlite {
        store: SqliteStore,
        artifacts: ArtifactMetadataRepo,
        deletions: DeletionRepo,
    },
    Postgres {
        persistence: Arc<tokio::sync::RwLock<Option<PostgresStore>>>,
        retention_days: i64,
    },
}

impl std::fmt::Debug for Application {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ObjectApplication")
            .field(
                "backend",
                &match self {
                    Self::Sqlite { .. } => "sqlite",
                    Self::Postgres { .. } => "postgres",
                },
            )
            .finish()
    }
}

impl Application {
    pub(crate) fn sqlite(store: &SqliteStore, retention_days: i64) -> Self {
        Self::Sqlite {
            store: store.clone(),
            artifacts: store.artifact_metadata(retention_days),
            deletions: store.deletions(),
        }
    }

    pub(crate) fn postgres(
        persistence: Arc<tokio::sync::RwLock<Option<PostgresStore>>>,
        retention_days: i64,
    ) -> Self {
        Self::Postgres {
            persistence,
            retention_days,
        }
    }

    async fn postgres_store(&self) -> Result<PostgresStore, StoreError> {
        let Self::Postgres { persistence, .. } = self else {
            unreachable!("postgres store requested from sqlite application")
        };
        persistence
            .read()
            .await
            .clone()
            .ok_or_else(|| StoreError::Conflict("持久化尚未就绪".into()))
    }

    pub(crate) async fn list_repository_items(
        &self,
        project_ids: &[i64],
        filter: &ArtifactRepositoryFilter,
    ) -> Result<Vec<ArtifactRepositoryItemRow>, StoreError> {
        match self {
            Self::Sqlite { artifacts, .. } => {
                artifacts.list_repository_items(project_ids, filter).await
            }
            Self::Postgres { retention_days, .. } => {
                self.postgres_store()
                    .await?
                    .artifacts(*retention_days)
                    .list_repository_items(project_ids, filter)
                    .await
            }
        }
    }

    pub(crate) async fn count_local_artifacts(
        &self,
        project_ids: &[i64],
    ) -> Result<i64, StoreError> {
        match self {
            Self::Sqlite { artifacts, .. } => artifacts.count_local_artifacts(project_ids).await,
            Self::Postgres { retention_days, .. } => {
                self.postgres_store()
                    .await?
                    .artifacts(*retention_days)
                    .count_local_artifacts(project_ids)
                    .await
            }
        }
    }

    pub(crate) async fn list_deletions(
        &self,
        project_id: i64,
    ) -> Result<Vec<DeletionJob>, StoreError> {
        match self {
            Self::Sqlite { deletions, .. } => deletions.list_by_project(project_id).await,
            Self::Postgres { .. } => {
                self.postgres_store()
                    .await?
                    .deletions()
                    .list_by_project(project_id)
                    .await
            }
        }
    }

    pub(crate) async fn retry_deletion(
        &self,
        project_id: i64,
        deletion_id: i64,
    ) -> Result<Option<DeletionJob>, StoreError> {
        match self {
            Self::Sqlite { deletions, .. } => deletions.retry(project_id, deletion_id).await,
            Self::Postgres { .. } => {
                self.postgres_store()
                    .await?
                    .deletions()
                    .retry(project_id, deletion_id)
                    .await
            }
        }
    }

    pub(crate) async fn claim_deletion(
        &self,
        now: i64,
    ) -> Result<Option<ClaimedDeletion>, StoreError> {
        match self {
            Self::Sqlite { deletions, .. } => deletions.claim_next(now).await,
            Self::Postgres { .. } => {
                self.postgres_store()
                    .await?
                    .deletions()
                    .claim_next(now)
                    .await
            }
        }
    }

    pub(crate) async fn deletion_object_keys(
        &self,
        job: &ClaimedDeletion,
    ) -> Result<Vec<String>, StoreError> {
        match self {
            Self::Sqlite { deletions, .. } => deletions.object_keys(job).await,
            Self::Postgres { .. } => {
                self.postgres_store()
                    .await?
                    .deletions()
                    .object_keys(job)
                    .await
            }
        }
    }

    pub(crate) async fn deletion_multipart_uploads(
        &self,
        job: &ClaimedDeletion,
    ) -> Result<Vec<MultipartUploadRow>, StoreError> {
        match self {
            Self::Sqlite { deletions, .. } => deletions.multipart_uploads(job).await,
            Self::Postgres { .. } => {
                self.postgres_store()
                    .await?
                    .deletions()
                    .multipart_uploads(job)
                    .await
            }
        }
    }

    pub(crate) async fn deletion_pending_objects(
        &self,
        job: &ClaimedDeletion,
    ) -> Result<Vec<PendingArtifactObject>, StoreError> {
        match self {
            Self::Sqlite { deletions, .. } => deletions.pending_artifact_objects(job).await,
            Self::Postgres { .. } => {
                self.postgres_store()
                    .await?
                    .deletions()
                    .pending_artifact_objects(job)
                    .await
            }
        }
    }

    pub(crate) async fn deletion_project_build_ids(
        &self,
        project_id: i64,
    ) -> Result<Vec<i64>, StoreError> {
        match self {
            Self::Sqlite { deletions, .. } => deletions.project_build_ids(project_id).await,
            Self::Postgres { .. } => {
                self.postgres_store()
                    .await?
                    .deletions()
                    .project_build_ids(project_id)
                    .await
            }
        }
    }

    pub(crate) async fn complete_deletion(&self, job: &ClaimedDeletion) -> Result<(), StoreError> {
        match self {
            Self::Sqlite { deletions, .. } => deletions.complete(job).await,
            Self::Postgres { .. } => self.postgres_store().await?.deletions().complete(job).await,
        }
    }

    pub(crate) async fn fail_deletion(&self, id: i64, error: &str) -> Result<(), StoreError> {
        match self {
            Self::Sqlite { deletions, .. } => deletions.fail(id, error).await,
            Self::Postgres { .. } => {
                self.postgres_store()
                    .await?
                    .deletions()
                    .fail(id, error)
                    .await
            }
        }
    }

    pub(crate) async fn check_consistency(
        &self,
        artifacts_root: &Path,
        s3: Option<&S3Client>,
        deep_hash: bool,
    ) -> Result<ConsistencyReport, StoreError> {
        match self {
            Self::Sqlite { store, .. } => {
                store.check_consistency(artifacts_root, s3, deep_hash).await
            }
            Self::Postgres { .. } => {
                self.postgres_store()
                    .await?
                    .check_consistency(artifacts_root, s3, deep_hash)
                    .await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sqlite_adapter_owns_repository_browser_and_consistency_paths() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
        let directory = crate::test_tempdir::tempdir_in(root).expect("data dir");
        let store = SqliteStore::open(directory.path())
            .await
            .expect("migration");
        let application = Application::sqlite(&store, 30);
        assert_eq!(
            application.count_local_artifacts(&[]).await.expect("count"),
            0
        );
        let report = application
            .check_consistency(directory.path().join("artifacts").as_path(), None, false)
            .await
            .expect("consistency");
        assert!(!report.deep_hash);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn postgres_adapter_reports_unready_persistence_without_sqlite_fallback() {
        let persistence = Arc::new(tokio::sync::RwLock::new(None));
        let application = Application::postgres(persistence, 30);
        let error = application
            .count_local_artifacts(&[])
            .await
            .expect_err("unready postgres");
        assert!(error.to_string().contains("持久化尚未就绪"));
    }
}
