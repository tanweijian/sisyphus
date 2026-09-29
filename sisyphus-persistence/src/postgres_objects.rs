//! PostgreSQL object repositories, owned by business persistence.
use crate::{
    artifacts::{postgres as artifacts, postgres_deletions as deletions},
    maintenance::{postgres_cleanup as cleanup, postgres_consistency as consistency},
    object_store::postgres_identity as s3_identity,
    postgres as management,
};
use crate::{database::StoreError, object_store::S3Client};
use std::path::Path;
impl crate::PostgresPersistence {
    /// Artifact metadata for this installation.
    pub fn artifacts(&self, retention_days: i64) -> artifacts::ArtifactMetadataRepo {
        artifacts::ArtifactMetadataRepo::new(self.pool().clone(), retention_days)
    }

    /// Persisted deletion jobs for artifacts and projects.
    pub fn deletions(&self) -> deletions::DeletionRepo {
        deletions::DeletionRepo::new(self.pool().clone())
    }

    /// Record and validate the S3 backend identity before using object references.
    pub fn s3_identity(&self) -> s3_identity::S3IdentityRepository {
        s3_identity::S3IdentityRepository::new(self.pool().clone())
    }

    /// Check metadata against local and S3 objects without changing either backend.
    pub async fn check_consistency(
        &self,
        root: &Path,
        s3: Option<&S3Client>,
        deep_hash: bool,
    ) -> Result<consistency::ConsistencyReport, StoreError> {
        consistency::run(self.pool(), root, s3, deep_hash).await
    }

    /// Delete a terminal build's retained local data and archive bodies.
    pub async fn delete_build_data(
        &self,
        root: &Path,
        build_id: i64,
        s3: Option<&S3Client>,
    ) -> Result<cleanup::CleanupReport, StoreError> {
        cleanup::delete_build_data_with_s3(self.pool(), root, build_id, s3).await
    }

    /// Remove archive bodies already marked permanently lost.
    pub async fn cleanup_lost_archives(&self, s3: Option<&S3Client>) -> Result<(), StoreError> {
        cleanup::cleanup_lost_archives(self.pool(), s3).await
    }

    /// Run the normal daily retention policy.
    pub async fn run_daily_cleanup(
        &self,
        root: std::path::PathBuf,
        retention: i64,
        log_retention: i64,
        s3: Option<std::sync::Arc<S3Client>>,
    ) {
        cleanup::run_daily_cleanup_with_log_retention(
            self.pool().clone(),
            root,
            retention,
            log_retention,
            s3,
        )
        .await
    }

    /// Project and administration repositories backed by this installation.
    pub fn management(&self) -> management::ManagementStore {
        management::ManagementStore::new(self.pool().clone())
    }
}
