//! Trigger business persistence shared by REST and the trigger engines.

pub use crate::sqlite::projects::triggers::{TriggerInput, TriggerKind, TriggerRepo, TriggerRow};

use sisyphus_storage::database::{StoreError, now_ms};
use sqlx::{PgPool, Row};

/// PostgreSQL trigger repository with the same operation names as SQLite.
/// SQL remains PostgreSQL-specific in the management implementation, while
/// this adapter owns the business-facing contract exposed by persistence.
#[derive(Debug, Clone)]
pub struct PostgresTriggerRepo {
    pool: PgPool,
}

impl PostgresTriggerRepo {
    /// Construct from the installation's PostgreSQL business pool.
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Create a trigger, rejecting duplicate `(project, pipeline, kind)` rows.
    pub async fn create(&self, input: TriggerInput) -> Result<TriggerRow, StoreError> {
        let now = now_ms();
        let row = sqlx::query("INSERT INTO triggers (project_id, pipeline_name, kind, spec, enabled, created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $6) RETURNING id")
            .bind(input.project_id).bind(&input.pipeline_name).bind(input.kind.as_str()).bind(&input.spec).bind(input.enabled).bind(now)
            .fetch_one(&self.pool).await;
        let row = match row {
            Ok(row) => row,
            Err(error)
                if error
                    .as_database_error()
                    .is_some_and(|db| db.code().as_deref() == Some("23505")) =>
            {
                return Err(StoreError::Unique(format!(
                    "触发器已存在：{}:{}",
                    input.pipeline_name,
                    input.kind.as_str()
                )));
            }
            Err(error) => return Err(error.into()),
        };
        self.get(row.try_get("id")?)
            .await?
            .ok_or_else(|| StoreError::NotFound("刚创建的触发器不存在".into()))
    }

    /// Patch spec and enabled state; `None` leaves a field unchanged.
    pub async fn update(
        &self,
        id: i64,
        spec: Option<&str>,
        enabled: Option<bool>,
    ) -> Result<bool, StoreError> {
        Ok(sqlx::query("UPDATE triggers SET spec = COALESCE($1, spec), enabled = COALESCE($2, enabled), updated_at = $3 WHERE id = $4")
            .bind(spec).bind(enabled).bind(now_ms()).bind(id).execute(&self.pool).await?.rows_affected() > 0)
    }

    /// Record a poll baseline and clear the last probe error.
    pub async fn record_baseline(
        &self,
        id: i64,
        commit: &str,
        probed_at: i64,
    ) -> Result<bool, StoreError> {
        Ok(sqlx::query("UPDATE triggers SET baseline_commit = $1, last_probe_at = $2, last_probe_error = NULL, updated_at = $3 WHERE id = $4")
            .bind(commit).bind(probed_at).bind(now_ms()).bind(id).execute(&self.pool).await?.rows_affected() > 0)
    }

    /// Record the latest probe result.
    pub async fn record_probe(
        &self,
        id: i64,
        probed_at: i64,
        error: Option<&str>,
    ) -> Result<bool, StoreError> {
        Ok(sqlx::query("UPDATE triggers SET last_probe_at = $1, last_probe_error = $2, updated_at = $3 WHERE id = $4")
            .bind(probed_at).bind(error).bind(now_ms()).bind(id).execute(&self.pool).await?.rows_affected() > 0)
    }

    /// Clear poll baseline and probe history.
    pub async fn reset_baseline(&self, id: i64) -> Result<bool, StoreError> {
        Ok(sqlx::query("UPDATE triggers SET baseline_commit = NULL, last_probe_at = NULL, last_probe_error = NULL, updated_at = $1 WHERE id = $2")
            .bind(now_ms()).bind(id).execute(&self.pool).await?.rows_affected() > 0)
    }

    /// List triggers for one pipeline.
    pub async fn list_by_pipeline(
        &self,
        project_id: i64,
        pipeline_name: &str,
    ) -> Result<Vec<TriggerRow>, StoreError> {
        sqlx::query("SELECT id, project_id, pipeline_name, kind, spec, enabled, baseline_commit, last_probe_at, last_probe_error, created_at, updated_at FROM triggers WHERE project_id = $1 AND pipeline_name = $2 ORDER BY kind")
            .bind(project_id).bind(pipeline_name).fetch_all(&self.pool).await?.into_iter().map(pg_trigger).collect()
    }

    /// List enabled triggers for the scheduler scan.
    pub async fn list_enabled(&self) -> Result<Vec<TriggerRow>, StoreError> {
        sqlx::query("SELECT id, project_id, pipeline_name, kind, spec, enabled, baseline_commit, last_probe_at, last_probe_error, created_at, updated_at FROM triggers WHERE enabled = TRUE ORDER BY id")
            .fetch_all(&self.pool).await?.into_iter().map(pg_trigger).collect()
    }

    /// Read a trigger by id.
    pub async fn get(&self, id: i64) -> Result<Option<TriggerRow>, StoreError> {
        sqlx::query("SELECT id, project_id, pipeline_name, kind, spec, enabled, baseline_commit, last_probe_at, last_probe_error, created_at, updated_at FROM triggers WHERE id = $1")
            .bind(id).fetch_optional(&self.pool).await?.map(pg_trigger).transpose()
    }

    /// Read a trigger by its project, pipeline and kind key.
    pub async fn get_by_key(
        &self,
        project_id: i64,
        pipeline_name: &str,
        kind: TriggerKind,
    ) -> Result<Option<TriggerRow>, StoreError> {
        sqlx::query("SELECT id, project_id, pipeline_name, kind, spec, enabled, baseline_commit, last_probe_at, last_probe_error, created_at, updated_at FROM triggers WHERE project_id = $1 AND pipeline_name = $2 AND kind = $3")
            .bind(project_id).bind(pipeline_name).bind(kind.as_str()).fetch_optional(&self.pool).await?.map(pg_trigger).transpose()
    }
}

fn pg_trigger(row: sqlx::postgres::PgRow) -> Result<TriggerRow, StoreError> {
    Ok(TriggerRow {
        id: row.try_get("id")?,
        project_id: row.try_get("project_id")?,
        pipeline_name: row.try_get("pipeline_name")?,
        kind: TriggerKind::parse(&row.try_get::<String, _>("kind")?)?,
        spec: row.try_get("spec")?,
        enabled: row.try_get("enabled")?,
        baseline_commit: row.try_get("baseline_commit")?,
        last_probe_at: row.try_get("last_probe_at")?,
        last_probe_error: row.try_get("last_probe_error")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}
