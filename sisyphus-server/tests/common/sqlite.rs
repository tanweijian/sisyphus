//! Shared SQLite fixture for Server unit and integration tests.
use sisyphus_persistence::SqlitePersistence;

use std::path::Path;

use sisyphus_persistence::database::StoreError;
use sqlx::SqlitePool;

/// Open the same persistence composition root used by the Server binary.
pub async fn migrated_bundle(data_dir: &Path) -> Result<SqlitePersistence, StoreError> {
    Ok(sisyphus_persistence::SqlitePersistence::open(data_dir).await?)
}

/// Clone the migrated database pool for tests that exercise existing repositories.
pub async fn migrated_pool(data_dir: &Path) -> Result<SqlitePool, StoreError> {
    Ok(migrated_bundle(data_dir).await?.pool().clone())
}
