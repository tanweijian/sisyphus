//! Transitional PostgreSQL object repositories, owned by business persistence.
use crate::{
    artifacts::{postgres as artifacts, postgres_deletions as deletions},
    legacy_management as management,
    maintenance::{postgres_cleanup as cleanup, postgres_consistency as consistency},
    object_store::postgres_identity as s3_identity,
};
use sisyphus_storage::{database::StoreError, object_store::S3Client, postgres::PgStore};
use std::path::Path;
/// Assemble business object repositories on a transitional PostgreSQL handle.
#[allow(async_fn_in_trait)]
pub trait PostgresObjects {
    /// Artifact metadata for this installation.
    fn artifacts(&self, retention_days: i64) -> artifacts::ArtifactMetadataRepo;
    /// Persisted deletion jobs for artifacts and projects.
    fn deletions(&self) -> deletions::DeletionRepo;
    /// Record and validate the S3 backend identity before using object references.
    fn s3_identity(&self) -> s3_identity::S3IdentityRepository;
    /// Check metadata against local and S3 objects without changing either backend.
    async fn check_consistency(
        &self,
        root: &Path,
        s3: Option<&S3Client>,
        deep_hash: bool,
    ) -> Result<consistency::ConsistencyReport, StoreError>;
    /// Delete a terminal build's retained local data and archive bodies.
    async fn delete_build_data(
        &self,
        root: &Path,
        build_id: i64,
        s3: Option<&S3Client>,
    ) -> Result<cleanup::CleanupReport, StoreError>;
    /// Remove archive bodies already marked permanently lost.
    async fn cleanup_lost_archives(&self, s3: Option<&S3Client>) -> Result<(), StoreError>;
    /// Run the normal daily retention policy.
    async fn run_daily_cleanup(
        &self,
        root: std::path::PathBuf,
        retention: i64,
        log_retention: i64,
        s3: Option<std::sync::Arc<S3Client>>,
    );
    /// Project and administration repositories backed by this installation.
    fn management(&self) -> management::ManagementStore;
}
impl PostgresObjects for PgStore {
    /// Artifact metadata for this installation.
    fn artifacts(&self, retention_days: i64) -> artifacts::ArtifactMetadataRepo {
        artifacts::ArtifactMetadataRepo::new(self.pool_for_maintenance().clone(), retention_days)
    }

    /// Persisted deletion jobs for artifacts and projects.
    fn deletions(&self) -> deletions::DeletionRepo {
        deletions::DeletionRepo::new(self.pool_for_maintenance().clone())
    }

    /// Record and validate the S3 backend identity before using object references.
    fn s3_identity(&self) -> s3_identity::S3IdentityRepository {
        s3_identity::S3IdentityRepository::new(self.pool_for_maintenance().clone())
    }

    /// Check metadata against local and S3 objects without changing either backend.
    async fn check_consistency(
        &self,
        root: &Path,
        s3: Option<&S3Client>,
        deep_hash: bool,
    ) -> Result<consistency::ConsistencyReport, StoreError> {
        consistency::run(self.pool_for_maintenance(), root, s3, deep_hash).await
    }

    /// Delete a terminal build's retained local data and archive bodies.
    async fn delete_build_data(
        &self,
        root: &Path,
        build_id: i64,
        s3: Option<&S3Client>,
    ) -> Result<cleanup::CleanupReport, StoreError> {
        cleanup::delete_build_data_with_s3(self.pool_for_maintenance(), root, build_id, s3).await
    }

    /// Remove archive bodies already marked permanently lost.
    async fn cleanup_lost_archives(&self, s3: Option<&S3Client>) -> Result<(), StoreError> {
        cleanup::cleanup_lost_archives(self.pool_for_maintenance(), s3).await
    }

    /// Run the normal daily retention policy.
    async fn run_daily_cleanup(
        &self,
        root: std::path::PathBuf,
        retention: i64,
        log_retention: i64,
        s3: Option<std::sync::Arc<S3Client>>,
    ) {
        cleanup::run_daily_cleanup_with_log_retention(
            self.pool_for_maintenance().clone(),
            root,
            retention,
            log_retention,
            s3,
        )
        .await
    }

    /// Project and administration repositories backed by this installation.
    fn management(&self) -> management::ManagementStore {
        management::ManagementStore::new(self.pool_for_maintenance().clone())
    }
}
