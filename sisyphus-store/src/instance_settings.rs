//! Typed, single-instance settings and atomic configuration-change audit.

use crate::smtp_config::{SmtpConfigRow, SmtpTls};
use crate::{database::StoreError, security::audit::AuditEvent};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, SqlitePool};
use utoipa::ToSchema;

pub(crate) mod build_storage;
pub use build_storage::BuildStorageSettings;
mod artifact_transfer;
pub use artifact_transfer::ArtifactTransferLimits;

/// An encrypted credential update; retention is resolved under the row lock.
pub enum SmtpPasswordUpdate {
    /// Keep the latest saved password, even when another writer replaced it.
    Keep,
    /// Replace with ciphertext produced by the application's master key.
    Replace(Vec<u8>),
    /// Clear the password for a relay that does not require authentication.
    Clear,
}

/// SMTP settings submitted independently of restart-bound settings groups.
pub struct SmtpSettingsUpdate {
    /// SMTP host.
    pub host: String,
    /// TCP port, validated by the application.
    pub port: i64,
    /// Optional authentication username.
    pub username: Option<String>,
    /// TLS mode.
    pub tls: SmtpTls,
    /// From address.
    pub from_address: String,
    /// Explicit encrypted credential action.
    pub password: SmtpPasswordUpdate,
}

type SmtpValues = (
    String,
    i64,
    Option<String>,
    Option<Vec<u8>>,
    String,
    String,
    String,
    i64,
);

fn smtp_row(values: SmtpValues) -> Result<SmtpConfigRow, StoreError> {
    let tls = SmtpTls::parse(&values.4)
        .ok_or_else(|| StoreError::InvalidStoredValue("SMTP TLS mode".into()))?;
    Ok(SmtpConfigRow {
        host: values.0,
        port: values.1,
        username: values.2,
        password_ciphertext: values.3,
        tls,
        from_address: values.5,
        updated_by: values.6,
        updated_at: values.7,
    })
}

/// Product settings saved in the database; changes take effect on restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct InstanceSettings {
    /// Allow users to register their own non-administrator account.
    pub registration_enabled: bool,
    /// Require user authentication when scraping `/metrics`.
    pub metrics_auth: bool,
    /// Scheduling defaults and independent build-data retention policies.
    pub runtime: RuntimePolicy,
}

/// Restart-bound runtime policy; units are explicit at every boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RuntimePolicy {
    /// Minutes before an offline Agent's unknown tasks fail; zero is immediate.
    pub orphan_grace_minutes: i64,
    /// Default minutes for newly created SCM poll triggers.
    pub poll_interval_minutes: i64,
    /// Days to retain local artifacts and legacy build logs; S3 artifacts stay permanent.
    pub retention_days: i64,
    /// Independent days from an attempt's execution end to log-archive expiry.
    pub log_retention_days: i64,
}

impl Default for RuntimePolicy {
    fn default() -> Self {
        Self {
            orphan_grace_minutes: 10,
            poll_interval_minutes: 5,
            retention_days: 30,
            log_retention_days: 30,
        }
    }
}

impl RuntimePolicy {
    /// Validate intervals and bound duration arithmetic to representable milliseconds.
    pub fn validation_errors(self) -> Vec<(&'static str, &'static str)> {
        let mut errors = Vec::new();
        for (field, value, minimum, multiplier) in [
            ("orphan_grace_minutes", self.orphan_grace_minutes, 0, 60_000),
            (
                "poll_interval_minutes",
                self.poll_interval_minutes,
                1,
                60_000,
            ),
            ("retention_days", self.retention_days, 1, 86_400_000),
            ("log_retention_days", self.log_retention_days, 1, 86_400_000),
        ] {
            if value < minimum || value > i64::MAX / multiplier {
                errors.push((field, "value is outside the supported duration range"));
            }
        }
        errors
    }
}

/// Update complete settings groups while retaining all other groups under the row lock.
#[derive(Debug, Default, Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct InstanceSettingsUpdate {
    /// Both security switches must be supplied together, or both omitted.
    pub registration_enabled: Option<bool>,
    /// Require authentication on metrics.
    pub metrics_auth: Option<bool>,
    /// Complete runtime group; omission keeps its latest saved values.
    pub runtime: Option<RuntimePolicy>,
}

impl InstanceSettingsUpdate {
    /// Reject incomplete groups and empty writes before persistence.
    pub fn validation_errors(self) -> Vec<(&'static str, &'static str)> {
        let mut errors = Vec::new();
        if self.registration_enabled.is_some() != self.metrics_auth.is_some() {
            errors.push((
                "registration_enabled",
                "both security switches must be supplied together",
            ));
        }
        if self.registration_enabled.is_none()
            && self.metrics_auth.is_none()
            && self.runtime.is_none()
        {
            errors.push(("settings", "at least one settings group is required"));
        }
        if let Some(runtime) = self.runtime {
            errors.extend(runtime.validation_errors());
        }
        errors
    }

    fn apply(self, previous: InstanceSettings) -> InstanceSettings {
        InstanceSettings {
            registration_enabled: self
                .registration_enabled
                .unwrap_or(previous.registration_enabled),
            metrics_auth: self.metrics_auth.unwrap_or(previous.metrics_auth),
            runtime: self.runtime.unwrap_or(previous.runtime),
        }
    }
}

impl Default for InstanceSettings {
    fn default() -> Self {
        Self {
            registration_enabled: false,
            metrics_auth: true,
            runtime: RuntimePolicy::default(),
        }
    }
}

impl From<(bool, bool, i64, i64, i64, i64)> for InstanceSettings {
    fn from(
        (
            registration_enabled,
            metrics_auth,
            orphan_grace_minutes,
            poll_interval_minutes,
            retention_days,
            log_retention_days,
        ): (bool, bool, i64, i64, i64, i64),
    ) -> Self {
        Self {
            registration_enabled,
            metrics_auth,
            runtime: RuntimePolicy {
                orphan_grace_minutes,
                poll_interval_minutes,
                retention_days,
                log_retention_days,
            },
        }
    }
}

#[derive(Debug, Clone)]
enum Backend {
    Sqlite(SqlitePool),
    Postgres(PgPool),
}

/// Business repository for the singleton settings row.
#[derive(Debug, Clone)]
pub struct InstanceSettingsRepo(Backend);

impl InstanceSettingsRepo {
    pub(crate) fn sqlite(pool: SqlitePool) -> Self {
        Self(Backend::Sqlite(pool))
    }
    pub(crate) fn postgres(pool: PgPool) -> Self {
        Self(Backend::Postgres(pool))
    }

    /// Read the latest SMTP values. NULL host explicitly means unconfigured.
    pub async fn get_smtp(&self) -> Result<Option<SmtpConfigRow>, StoreError> {
        const QUERY: &str = "SELECT smtp_host, smtp_port, smtp_username, smtp_password_ciphertext, smtp_tls, smtp_from_address, smtp_updated_by, smtp_updated_at FROM instance_settings WHERE id = 1 AND smtp_host IS NOT NULL";
        let values = match &self.0 {
            Backend::Sqlite(pool) => {
                sqlx::query_as::<_, SmtpValues>(QUERY)
                    .fetch_optional(pool)
                    .await?
            }
            Backend::Postgres(pool) => {
                sqlx::query_as::<_, SmtpValues>(QUERY)
                    .fetch_optional(pool)
                    .await?
            }
        };
        values.map(smtp_row).transpose()
    }

    /// Save only SMTP columns with credential retention and audit atomically.
    pub async fn set_smtp(
        &self,
        update: SmtpSettingsUpdate,
        actor: &str,
        now: i64,
    ) -> Result<SmtpConfigRow, StoreError> {
        let detail = serde_json::json!({
            "host": update.host, "port": update.port, "username": update.username,
            "tls": update.tls, "from_address": update.from_address,
            "password_changed": !matches!(update.password, SmtpPasswordUpdate::Keep),
        })
        .to_string();
        let ciphertext = match &self.0 {
            Backend::Sqlite(pool) => {
                let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
                let (previous,): (Option<Vec<u8>>,) = sqlx::query_as(
                    "SELECT smtp_password_ciphertext FROM instance_settings WHERE id = 1",
                )
                .fetch_one(&mut *tx)
                .await?;
                let ciphertext = resolve_password(update.password, previous);
                sqlx::query("UPDATE instance_settings SET smtp_host = ?, smtp_port = ?, smtp_username = ?, smtp_password_ciphertext = ?, smtp_tls = ?, smtp_from_address = ?, smtp_updated_by = ?, smtp_updated_at = ? WHERE id = 1")
                    .bind(&update.host).bind(update.port).bind(&update.username).bind(&ciphertext)
                    .bind(update.tls.as_str()).bind(&update.from_address).bind(actor).bind(now)
                    .execute(&mut *tx).await?;
                crate::security::audit::AuditRepo::insert_on(
                    &mut tx,
                    now,
                    actor,
                    AuditEvent::SmtpConfigChanged,
                    None,
                    Some(&detail),
                )
                .await?;
                tx.commit().await?;
                ciphertext
            }
            Backend::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                let (previous,): (Option<Vec<u8>>,) = sqlx::query_as("SELECT smtp_password_ciphertext FROM instance_settings WHERE id = 1 FOR UPDATE")
                    .fetch_one(&mut *tx).await?;
                let ciphertext = resolve_password(update.password, previous);
                sqlx::query("UPDATE instance_settings SET smtp_host = $1, smtp_port = $2, smtp_username = $3, smtp_password_ciphertext = $4, smtp_tls = $5, smtp_from_address = $6, smtp_updated_by = $7, smtp_updated_at = $8 WHERE id = 1")
                    .bind(&update.host).bind(update.port).bind(&update.username).bind(&ciphertext)
                    .bind(update.tls.as_str()).bind(&update.from_address).bind(actor).bind(now)
                    .execute(&mut *tx).await?;
                sqlx::query(
                    "INSERT INTO audit_log (ts, actor, event_type, detail) VALUES ($1, $2, $3, $4)",
                )
                .bind(now)
                .bind(actor)
                .bind(AuditEvent::SmtpConfigChanged.as_str())
                .bind(&detail)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                ciphertext
            }
        };
        Ok(SmtpConfigRow {
            host: update.host,
            port: update.port,
            username: update.username,
            password_ciphertext: ciphertext,
            tls: update.tls,
            from_address: update.from_address,
            updated_by: actor.to_owned(),
            updated_at: now,
        })
    }

    /// Load the saved values. A missing row is an error, never a silent reset.
    pub async fn get(&self) -> Result<InstanceSettings, StoreError> {
        let values =
            match &self.0 {
                Backend::Sqlite(pool) => sqlx::query_as::<_, (bool, bool, i64, i64, i64, i64)>(
                    "SELECT registration_enabled, metrics_auth, orphan_grace_minutes, poll_interval_minutes, retention_days, log_retention_days FROM instance_settings WHERE id = 1",
                )
                .fetch_one(pool)
                .await?,
                Backend::Postgres(pool) => sqlx::query_as::<_, (bool, bool, i64, i64, i64, i64)>(
                    "SELECT registration_enabled, metrics_auth, orphan_grace_minutes, poll_interval_minutes, retention_days, log_retention_days FROM instance_settings WHERE id = 1",
                )
                .fetch_one(pool)
                .await?,
            };
        Ok(values.into())
    }

    /// Save the complete typed combination with its audit in one transaction.
    /// Concurrent writers serialize before reading the previous values.
    /// Identical saves do not produce a configuration-change event.
    pub async fn set(
        &self,
        settings: InstanceSettings,
        actor: &str,
        now: i64,
    ) -> Result<(), StoreError> {
        self.update(
            InstanceSettingsUpdate {
                registration_enabled: Some(settings.registration_enabled),
                metrics_auth: Some(settings.metrics_auth),
                runtime: Some(settings.runtime),
            },
            actor,
            now,
        )
        .await?;
        Ok(())
    }

    /// Apply only the submitted groups, with atomic audit and concurrent-writer protection.
    pub async fn update(
        &self,
        update: InstanceSettingsUpdate,
        actor: &str,
        now: i64,
    ) -> Result<InstanceSettings, StoreError> {
        if !update.validation_errors().is_empty() {
            return Err(StoreError::InvalidStoredValue(
                "invalid instance settings".into(),
            ));
        }
        let settings = match &self.0 {
            Backend::Sqlite(pool) => {
                let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
                let previous: (bool, bool, i64, i64, i64, i64) = sqlx::query_as(
                    "SELECT registration_enabled, metrics_auth, orphan_grace_minutes, poll_interval_minutes, retention_days, log_retention_days FROM instance_settings WHERE id = 1",
                )
                .fetch_one(&mut *tx)
                .await?;
                let previous = InstanceSettings::from(previous);
                let settings = update.apply(previous);
                if previous != settings {
                    sqlx::query("UPDATE instance_settings SET registration_enabled = ?, metrics_auth = ?, orphan_grace_minutes = ?, poll_interval_minutes = ?, retention_days = ?, log_retention_days = ?, updated_by = ?, updated_at = ? WHERE id = 1")
                        .bind(settings.registration_enabled).bind(settings.metrics_auth)
                        .bind(settings.runtime.orphan_grace_minutes).bind(settings.runtime.poll_interval_minutes)
                        .bind(settings.runtime.retention_days).bind(settings.runtime.log_retention_days).bind(actor).bind(now)
                        .execute(&mut *tx).await?;
                    crate::security::audit::AuditRepo::insert_on(
                        &mut tx,
                        now,
                        actor,
                        AuditEvent::InstanceSettingsChanged,
                        None,
                        Some(&change_detail(previous, settings)),
                    )
                    .await?;
                }
                tx.commit().await?;
                settings
            }
            Backend::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                let previous: (bool, bool, i64, i64, i64, i64) = sqlx::query_as(
                    "SELECT registration_enabled, metrics_auth, orphan_grace_minutes, poll_interval_minutes, retention_days, log_retention_days FROM instance_settings WHERE id = 1 FOR UPDATE"
                ).fetch_one(&mut *tx).await?;
                let previous = InstanceSettings::from(previous);
                let settings = update.apply(previous);
                if previous != settings {
                    sqlx::query("UPDATE instance_settings SET registration_enabled = $1, metrics_auth = $2, orphan_grace_minutes = $3, poll_interval_minutes = $4, retention_days = $5, log_retention_days = $6, updated_by = $7, updated_at = $8 WHERE id = 1")
                        .bind(settings.registration_enabled).bind(settings.metrics_auth)
                        .bind(settings.runtime.orphan_grace_minutes).bind(settings.runtime.poll_interval_minutes)
                        .bind(settings.runtime.retention_days).bind(settings.runtime.log_retention_days).bind(actor).bind(now)
                        .execute(&mut *tx).await?;
                    sqlx::query("INSERT INTO audit_log (ts, actor, event_type, detail) VALUES ($1, $2, $3, $4)")
                        .bind(now).bind(actor).bind(AuditEvent::InstanceSettingsChanged.as_str())
                        .bind(change_detail(previous, settings)).execute(&mut *tx).await?;
                }
                tx.commit().await?;
                settings
            }
        };
        Ok(settings)
    }
}

fn resolve_password(update: SmtpPasswordUpdate, previous: Option<Vec<u8>>) -> Option<Vec<u8>> {
    match update {
        SmtpPasswordUpdate::Keep => previous,
        SmtpPasswordUpdate::Replace(ciphertext) => Some(ciphertext),
        SmtpPasswordUpdate::Clear => None,
    }
}

fn change_detail(before: InstanceSettings, after: InstanceSettings) -> String {
    serde_json::json!({"before": before, "after": after}).to_string()
}
