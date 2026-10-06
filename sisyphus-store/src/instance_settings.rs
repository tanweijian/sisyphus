//! Typed, single-instance settings and atomic configuration-change audit.

use crate::{database::StoreError, security::audit::AuditEvent};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, SqlitePool};
use utoipa::ToSchema;

/// Product settings saved in the database; changes take effect on restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct InstanceSettings {
    /// Allow users to register their own non-administrator account.
    pub registration_enabled: bool,
    /// Require user authentication when scraping `/metrics`.
    pub metrics_auth: bool,
}

impl Default for InstanceSettings {
    fn default() -> Self {
        Self {
            registration_enabled: false,
            metrics_auth: true,
        }
    }
}

impl From<(bool, bool)> for InstanceSettings {
    fn from((registration_enabled, metrics_auth): (bool, bool)) -> Self {
        Self {
            registration_enabled,
            metrics_auth,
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

    /// Load the saved values. A missing row is an error, never a silent reset.
    pub async fn get(&self) -> Result<InstanceSettings, StoreError> {
        let values =
            match &self.0 {
                Backend::Sqlite(pool) => sqlx::query_as::<_, (bool, bool)>(
                    "SELECT registration_enabled, metrics_auth FROM instance_settings WHERE id = 1",
                )
                .fetch_one(pool)
                .await?,
                Backend::Postgres(pool) => sqlx::query_as::<_, (bool, bool)>(
                    "SELECT registration_enabled, metrics_auth FROM instance_settings WHERE id = 1",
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
        match &self.0 {
            Backend::Sqlite(pool) => {
                let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
                let previous: (bool, bool) = sqlx::query_as(
                    "SELECT registration_enabled, metrics_auth FROM instance_settings WHERE id = 1",
                )
                .fetch_one(&mut *tx)
                .await?;
                let previous = InstanceSettings::from(previous);
                if previous != settings {
                    sqlx::query("UPDATE instance_settings SET registration_enabled = ?, metrics_auth = ?, updated_by = ?, updated_at = ? WHERE id = 1")
                        .bind(settings.registration_enabled).bind(settings.metrics_auth).bind(actor).bind(now)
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
            }
            Backend::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                let previous: (bool, bool) = sqlx::query_as(
                    "SELECT registration_enabled, metrics_auth FROM instance_settings WHERE id = 1 FOR UPDATE"
                ).fetch_one(&mut *tx).await?;
                let previous = InstanceSettings::from(previous);
                if previous != settings {
                    sqlx::query("UPDATE instance_settings SET registration_enabled = $1, metrics_auth = $2, updated_by = $3, updated_at = $4 WHERE id = 1")
                        .bind(settings.registration_enabled).bind(settings.metrics_auth).bind(actor).bind(now)
                        .execute(&mut *tx).await?;
                    sqlx::query("INSERT INTO audit_log (ts, actor, event_type, detail) VALUES ($1, $2, $3, $4)")
                        .bind(now).bind(actor).bind(AuditEvent::InstanceSettingsChanged.as_str())
                        .bind(change_detail(previous, settings)).execute(&mut *tx).await?;
                }
                tx.commit().await?;
            }
        }
        Ok(())
    }
}

fn change_detail(before: InstanceSettings, after: InstanceSettings) -> String {
    serde_json::json!({"before": before, "after": after}).to_string()
}
