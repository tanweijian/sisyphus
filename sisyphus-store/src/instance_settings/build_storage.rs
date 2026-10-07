//! The storage group of the singleton row, independent of other settings groups.
use super::{Backend, InstanceSettingsRepo};
use crate::database::StoreError;

/// Saved build storage, with both long-lived credentials encrypted.
#[derive(Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct BuildStorageSettings {
    /// Common destination for newly enqueued builds.
    pub build_data_backend: String,
    /// NULL means S3 has not been configured.
    pub s3_endpoint: Option<String>,
    /// Signing region.
    pub s3_region: Option<String>,
    /// Existing bucket name.
    pub s3_bucket: Option<String>,
    /// Object namespace.
    pub s3_prefix: String,
    /// Use path-style addressing.
    pub s3_path_style: bool,
    /// Additional TLS CA file.
    pub s3_ca_path: Option<String>,
    /// Master-key-encrypted access key.
    pub s3_access_key_ciphertext: Option<Vec<u8>>,
    /// Master-key-encrypted secret key.
    pub s3_secret_key_ciphertext: Option<Vec<u8>>,
}

impl Default for BuildStorageSettings {
    fn default() -> Self {
        Self {
            build_data_backend: "local".into(),
            s3_endpoint: None,
            s3_region: None,
            s3_bucket: None,
            s3_prefix: String::new(),
            s3_path_style: true,
            s3_ca_path: None,
            s3_access_key_ciphertext: None,
            s3_secret_key_ciphertext: None,
        }
    }
}

impl std::fmt::Debug for BuildStorageSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuildStorageSettings")
            .field("build_data_backend", &self.build_data_backend)
            .field("s3_endpoint", &self.s3_endpoint)
            .finish_non_exhaustive()
    }
}

impl InstanceSettingsRepo {
    /// Read persisted build storage; never fall back to file configuration.
    pub async fn get_build_storage(&self) -> Result<BuildStorageSettings, StoreError> {
        const QUERY: &str = "SELECT build_data_backend, s3_endpoint, s3_region, s3_bucket, s3_prefix, s3_path_style, s3_ca_path, s3_access_key_ciphertext, s3_secret_key_ciphertext FROM instance_settings WHERE id = 1";
        Ok(match &self.0 {
            Backend::Sqlite(pool) => sqlx::query_as(QUERY).fetch_one(pool).await?,
            Backend::Postgres(pool) => sqlx::query_as(QUERY).fetch_one(pool).await?,
        })
    }

    /// Save only storage columns and audit atomically. Reject stale credential
    /// validation rather than committing credentials changed by another writer.
    pub async fn set_build_storage(
        &self,
        previous: &BuildStorageSettings,
        settings: &BuildStorageSettings,
        actor: &str,
        now: i64,
    ) -> Result<(), StoreError> {
        match &self.0 {
            Backend::Sqlite(pool) => {
                let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
                let current: BuildStorageSettings = sqlx::query_as("SELECT build_data_backend, s3_endpoint, s3_region, s3_bucket, s3_prefix, s3_path_style, s3_ca_path, s3_access_key_ciphertext, s3_secret_key_ciphertext FROM instance_settings WHERE id = 1").fetch_one(&mut *tx).await?;
                if &current != previous {
                    return Err(StoreError::Conflict("存储设置已变更，请刷新后重试".into()));
                }
                sqlite_write(&mut tx, settings).await?;
                if &current != settings {
                    crate::security::audit::AuditRepo::insert_on(
                        &mut tx,
                        now,
                        actor,
                        crate::security::audit::AuditEvent::InstanceSettingsChanged,
                        None,
                        Some(&audit_detail(&current, settings)),
                    )
                    .await?;
                }
                tx.commit().await?;
            }
            Backend::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                let current: BuildStorageSettings = sqlx::query_as("SELECT build_data_backend, s3_endpoint, s3_region, s3_bucket, s3_prefix, s3_path_style, s3_ca_path, s3_access_key_ciphertext, s3_secret_key_ciphertext FROM instance_settings WHERE id = 1 FOR UPDATE").fetch_one(&mut *tx).await?;
                if &current != previous {
                    return Err(StoreError::Conflict("存储设置已变更，请刷新后重试".into()));
                }
                postgres_write(&mut tx, settings).await?;
                if &current != settings {
                    sqlx::query("INSERT INTO audit_log (ts, actor, event_type, detail) VALUES ($1, $2, 'instance_settings_changed', $3)").bind(now).bind(actor).bind(audit_detail(&current, settings)).execute(&mut *tx).await?;
                }
                tx.commit().await?;
            }
        }
        Ok(())
    }
}

fn audit_detail(before: &BuildStorageSettings, after: &BuildStorageSettings) -> String {
    let public = |row: &BuildStorageSettings| {
        serde_json::json!({
            "build_data_backend": row.build_data_backend, "s3_configured": row.s3_endpoint.is_some(),
            "endpoint": row.s3_endpoint, "region": row.s3_region, "bucket": row.s3_bucket,
            "prefix": row.s3_prefix, "path_style": row.s3_path_style, "ca_path": row.s3_ca_path,
        })
    };
    serde_json::json!({"group":"build_storage", "before": public(before), "after": public(after),
        "credentials_changed": before.s3_access_key_ciphertext != after.s3_access_key_ciphertext || before.s3_secret_key_ciphertext != after.s3_secret_key_ciphertext}).to_string()
}

// Setup and administrator updates use the same checked storage write, within
// their respective business transactions. SQL and driver types stay here.
macro_rules! storage_writer {
    ($name:ident, $db:ty, $query:literal) => {
        pub(crate) async fn $name(tx: &mut sqlx::Transaction<'_, $db>, settings: &BuildStorageSettings) -> Result<(), StoreError> {
            let refs: i64 = sqlx::query_scalar("SELECT (SELECT COUNT(*) FROM builds WHERE data_backend = 's3') + (SELECT COUNT(*) FROM artifacts WHERE backend = 's3') + (SELECT COUNT(*) FROM log_archives WHERE backend = 's3') + (SELECT COUNT(*) FROM log_archive_publish_candidates)").fetch_one(&mut **tx).await?;
            let identity: Option<(String,String,String,String)> = sqlx::query_as("SELECT endpoint, region, bucket, prefix FROM s3_backend_identity WHERE id = 1").fetch_optional(&mut **tx).await?;
            if refs > 0 && !identity.as_ref().is_some_and(|(endpoint,region,bucket,prefix)| {
                settings.s3_endpoint.as_ref() == Some(endpoint) && settings.s3_region.as_ref() == Some(region) && settings.s3_bucket.as_ref() == Some(bucket) && &settings.s3_prefix == prefix
            }) { return Err(StoreError::Conflict("S3 后端身份与已有构建或对象引用不一致".into())); }
            sqlx::query($query)
                .bind(&settings.build_data_backend).bind(&settings.s3_endpoint).bind(&settings.s3_region).bind(&settings.s3_bucket)
                .bind(&settings.s3_prefix).bind(settings.s3_path_style).bind(&settings.s3_ca_path)
                .bind(&settings.s3_access_key_ciphertext).bind(&settings.s3_secret_key_ciphertext)
                .execute(&mut **tx).await?;
            Ok(())
        }
    };
}
storage_writer!(
    sqlite_write,
    sqlx::Sqlite,
    "UPDATE instance_settings SET build_data_backend = ?, s3_endpoint = ?, s3_region = ?, s3_bucket = ?, s3_prefix = ?, s3_path_style = ?, s3_ca_path = ?, s3_access_key_ciphertext = ?, s3_secret_key_ciphertext = ? WHERE id = 1"
);
storage_writer!(
    postgres_write,
    sqlx::Postgres,
    "UPDATE instance_settings SET build_data_backend = $1, s3_endpoint = $2, s3_region = $3, s3_bucket = $4, s3_prefix = $5, s3_path_style = $6, s3_ca_path = $7, s3_access_key_ciphertext = $8, s3_secret_key_ciphertext = $9 WHERE id = 1"
);
