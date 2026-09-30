//! Business object keys and S3 identity over generic infrastructure adapters.

pub mod keys;
/// PostgreSQL S3 identity repository.
pub mod postgres_identity;
pub mod s3_identity;

use crate::database::StoreError;
pub use keys::{ObjectClass, ObjectPhase, artifact_blob_name, object_key};
pub use s3_identity::{S3BackendIdentity, S3IdentityRepo};
pub use sisyphus_storage::object_store::*;

/// Validate bucket access and bind the configured backend to persisted references.
pub async fn prepare_s3_with_identity(
    identity: &S3IdentityRepo,
    cfg: Option<&S3Config>,
) -> Result<Option<S3Client>, StorageError> {
    let Some(cfg) = cfg else { return Ok(None) };
    let client = S3Client::new(cfg)?;
    client.head_bucket().await?;
    identity
        .ensure_compatible(&S3BackendIdentity::from_config(cfg))
        .await
        .map_err(|error| StorageError::Config(error.to_string()))?;
    Ok(Some(client))
}
