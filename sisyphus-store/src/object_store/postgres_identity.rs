//! PostgreSQL record of the configured S3 backend identity.

use crate::{
    database::{StoreError, now_ms},
    object_store::S3BackendIdentity,
};
use sqlx::PgPool;

/// Persisted identity of the S3 backend that owns object references.
#[derive(Debug, Clone)]
pub struct S3IdentityRepository {
    pool: PgPool,
}

impl S3IdentityRepository {
    /// Construct the identity repository from the migrated pool.
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Read the identity recorded for this installation.
    pub async fn get(&self) -> Result<Option<S3BackendIdentity>, StoreError> {
        Ok(sqlx::query_as::<_, (String, String, String, String)>(
            "SELECT endpoint,region,bucket,prefix FROM s3_backend_identity WHERE id=1",
        )
        .fetch_optional(&self.pool)
        .await?
        .map(|(endpoint, region, bucket, prefix)| S3BackendIdentity {
            endpoint,
            region,
            bucket,
            prefix,
        }))
    }

    /// Whether builds or objects still reference the configured backend.
    pub async fn has_object_refs(&self) -> Result<bool, StoreError> {
        let n: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM builds WHERE data_backend='s3')+
            (SELECT COUNT(*) FROM artifacts WHERE backend='s3')+
            (SELECT COUNT(*) FROM log_archives WHERE backend='s3')+
            (SELECT COUNT(*) FROM log_archive_publish_candidates)",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(n > 0)
    }

    /// Reject an S3 backend change while object references exist.
    pub async fn ensure_compatible(&self, identity: &S3BackendIdentity) -> Result<(), StoreError> {
        if let Some(existing) = self.get().await? {
            if existing == *identity {
                return Ok(());
            }
            if self.has_object_refs().await? {
                return Err(StoreError::Invalid(
                    "S3 后端配置与已存储的对象引用不一致".into(),
                ));
            }
        }
        sqlx::query(
            "INSERT INTO s3_backend_identity (id,endpoint,region,bucket,prefix,recorded_at)
            VALUES (1,$1,$2,$3,$4,$5) ON CONFLICT (id) DO UPDATE SET
            endpoint=EXCLUDED.endpoint,region=EXCLUDED.region,bucket=EXCLUDED.bucket,
            prefix=EXCLUDED.prefix,recorded_at=EXCLUDED.recorded_at",
        )
        .bind(&identity.endpoint)
        .bind(&identity.region)
        .bind(&identity.bucket)
        .bind(&identity.prefix)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
