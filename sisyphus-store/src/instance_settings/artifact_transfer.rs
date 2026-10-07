//! Restart-bound artifact quotas and S3 segmentation saved on the singleton row.

use super::{Backend, InstanceSettingsRepo};
use crate::{database::StoreError, security::audit::AuditEvent};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Artifact publication quotas and S3 transfer parameters, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ArtifactTransferLimits {
    /// Maximum size of one artifact (1 byte through 5 TiB).
    pub single_file_limit: u64,
    /// Total bytes published by one job attempt (at most a JSON safe integer).
    pub task_limit: u64,
    /// Multipart upload threshold (1 byte through 5 GiB).
    pub multipart_threshold: u64,
    /// Preferred upload part size (5 MiB through 5 GiB).
    pub multipart_part_size: u64,
    /// CopyObject boundary (1 byte through 5 GiB).
    pub copy_object_limit: u64,
    /// Preferred multipart copy part size (5 MiB through 5 GiB).
    pub copy_part_size: u64,
}

impl Default for ArtifactTransferLimits {
    fn default() -> Self {
        Self {
            single_file_limit: 10 * 1024 * 1024 * 1024,
            task_limit: 20 * 1024 * 1024 * 1024,
            multipart_threshold: 100 * 1024 * 1024,
            multipart_part_size: 64 * 1024 * 1024,
            copy_object_limit: 5 * 1024 * 1024 * 1024,
            copy_part_size: 512 * 1024 * 1024,
        }
    }
}

impl ArtifactTransferLimits {
    /// Named values used to compare a saved group with its effective snapshot.
    pub fn fields(&self) -> [(&'static str, u64); 6] {
        [
            ("single_file_limit", self.single_file_limit),
            ("task_limit", self.task_limit),
            ("multipart_threshold", self.multipart_threshold),
            ("multipart_part_size", self.multipart_part_size),
            ("copy_object_limit", self.copy_object_limit),
            ("copy_part_size", self.copy_part_size),
        ]
    }

    /// Validate ranges and the relationship between the two publication quotas.
    pub fn validate(&self) -> Result<(), Vec<(&'static str, String)>> {
        const MIB: u64 = 1024 * 1024;
        const GIB: u64 = 1024 * MIB;
        let mut errors = Vec::new();
        for ((name, value), (min, max)) in self.fields().into_iter().zip([
            (1, 5 * 1024 * GIB),
            (1, 9_007_199_254_740_991),
            (1, 5 * GIB),
            (5 * MIB, 5 * GIB),
            (1, 5 * GIB),
            (5 * MIB, 5 * GIB),
        ]) {
            if !(min..=max).contains(&value) {
                errors.push((name, format!("须为 {min} 至 {max} 字节的整数")));
            }
        }
        if self.single_file_limit > self.task_limit {
            errors.push((
                "single_file_limit",
                "单文件限额不得大于单任务发布限额".into(),
            ));
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

impl From<ArtifactTransferLimits> for crate::artifacts::publication::TransferPolicy {
    fn from(limits: ArtifactTransferLimits) -> Self {
        Self {
            multipart_threshold: limits.multipart_threshold,
            multipart_part_size: limits.multipart_part_size,
            copy_object_limit: limits.copy_object_limit,
            copy_part_size: limits.copy_part_size,
        }
    }
}

type Values = (i64, i64, i64, i64, i64, i64);
const SELECT: &str = "SELECT artifact_single_file_limit, artifact_task_limit, artifact_multipart_threshold, artifact_multipart_part_size, artifact_copy_object_limit, artifact_copy_part_size FROM instance_settings WHERE id = 1";

fn decode(values: Values) -> Result<ArtifactTransferLimits, StoreError> {
    let limits = ArtifactTransferLimits {
        single_file_limit: values.0 as u64,
        task_limit: values.1 as u64,
        multipart_threshold: values.2 as u64,
        multipart_part_size: values.3 as u64,
        copy_object_limit: values.4 as u64,
        copy_part_size: values.5 as u64,
    };
    limits.validate().map_err(|errors| {
        StoreError::InvalidStoredValue(format!("artifact transfer: {errors:?}"))
    })?;
    Ok(limits)
}

impl InstanceSettingsRepo {
    /// Load artifact transfer settings; missing or invalid data fails startup.
    pub async fn get_artifact_transfer(&self) -> Result<ArtifactTransferLimits, StoreError> {
        let values = match &self.0 {
            Backend::Sqlite(pool) => sqlx::query_as::<_, Values>(SELECT).fetch_one(pool).await?,
            Backend::Postgres(pool) => sqlx::query_as::<_, Values>(SELECT).fetch_one(pool).await?,
        };
        decode(values)
    }

    /// Save only artifact columns and their audit atomically under the row lock.
    pub async fn set_artifact_transfer(
        &self,
        limits: ArtifactTransferLimits,
        actor: &str,
        now: i64,
    ) -> Result<(), StoreError> {
        limits.validate().map_err(|errors| {
            StoreError::InvalidStoredValue(format!("artifact transfer: {errors:?}"))
        })?;
        match &self.0 {
            Backend::Sqlite(pool) => {
                let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
                let previous = decode(
                    sqlx::query_as::<_, Values>(SELECT)
                        .fetch_one(&mut *tx)
                        .await?,
                )?;
                if previous != limits {
                    sqlx::query("UPDATE instance_settings SET artifact_single_file_limit = ?, artifact_task_limit = ?, artifact_multipart_threshold = ?, artifact_multipart_part_size = ?, artifact_copy_object_limit = ?, artifact_copy_part_size = ?, updated_by = ?, updated_at = ? WHERE id = 1")
                        .bind(limits.single_file_limit as i64).bind(limits.task_limit as i64).bind(limits.multipart_threshold as i64).bind(limits.multipart_part_size as i64).bind(limits.copy_object_limit as i64).bind(limits.copy_part_size as i64).bind(actor).bind(now).execute(&mut *tx).await?;
                    crate::security::audit::AuditRepo::insert_on(
                        &mut tx,
                        now,
                        actor,
                        AuditEvent::InstanceSettingsChanged,
                        None,
                        Some(&detail(previous, limits)),
                    )
                    .await?;
                }
                tx.commit().await?;
            }
            Backend::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                let previous = decode(sqlx::query_as::<_, Values>("SELECT artifact_single_file_limit, artifact_task_limit, artifact_multipart_threshold, artifact_multipart_part_size, artifact_copy_object_limit, artifact_copy_part_size FROM instance_settings WHERE id = 1 FOR UPDATE").fetch_one(&mut *tx).await?)?;
                if previous != limits {
                    sqlx::query("UPDATE instance_settings SET artifact_single_file_limit = $1, artifact_task_limit = $2, artifact_multipart_threshold = $3, artifact_multipart_part_size = $4, artifact_copy_object_limit = $5, artifact_copy_part_size = $6, updated_by = $7, updated_at = $8 WHERE id = 1")
                        .bind(limits.single_file_limit as i64).bind(limits.task_limit as i64).bind(limits.multipart_threshold as i64).bind(limits.multipart_part_size as i64).bind(limits.copy_object_limit as i64).bind(limits.copy_part_size as i64).bind(actor).bind(now).execute(&mut *tx).await?;
                    sqlx::query("INSERT INTO audit_log (ts, actor, event_type, detail) VALUES ($1, $2, $3, $4)").bind(now).bind(actor).bind(AuditEvent::InstanceSettingsChanged.as_str()).bind(detail(previous, limits)).execute(&mut *tx).await?;
                }
                tx.commit().await?;
            }
        }
        Ok(())
    }
}

fn detail(before: ArtifactTransferLimits, after: ArtifactTransferLimits) -> String {
    serde_json::json!({"group": "artifact_transfer", "before": before, "after": after}).to_string()
}
