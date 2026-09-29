//! Shared SQLite fixture for Server unit and integration tests.

use std::path::Path;

use sisyphus_persistence::bundle::StoreBundle;
use sisyphus_storage::database::StoreError;
use sqlx::SqlitePool;

/// Open the same persistence composition root used by the Server binary.
pub async fn migrated_bundle(data_dir: &Path) -> Result<StoreBundle, StoreError> {
    Ok(sisyphus_persistence::SqlitePersistence::open(data_dir)
        .await?
        .into_legacy_bundle())
}

/// Clone the migrated database pool for tests that exercise existing repositories.
pub async fn migrated_pool(data_dir: &Path) -> Result<SqlitePool, StoreError> {
    Ok(migrated_bundle(data_dir)
        .await?
        .sqlite_pool_compat()
        .clone())
}
