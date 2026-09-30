use sqlx::{Row, postgres::PgRow};

use super::ExecutionStore;
use crate::database::{StoreError, now_ms};
use crate::execution::{
    BuildDataBackend, BuildRow, BuildStatus, BuildTransition, StartBuild, TriggerSource,
};

const COLUMNS: &str = "id, project_id, pipeline_name, number, status, trigger, trigger_detail, attempt, snapshot, started_at, finished_at, cancelled_at, updated_at, data_backend";

fn build(row: PgRow) -> Result<BuildRow, StoreError> {
    Ok(BuildRow {
        id: row.try_get("id")?,
        project_id: row.try_get("project_id")?,
        pipeline_name: row.try_get("pipeline_name")?,
        number: row.try_get("number")?,
        status: BuildStatus::parse(&row.try_get::<String, _>("status")?)?,
        trigger: TriggerSource::parse(&row.try_get::<String, _>("trigger")?)?,
        trigger_detail: row.try_get("trigger_detail")?,
        attempt: row.try_get("attempt")?,
        snapshot: row.try_get("snapshot")?,
        data_backend: row
            .try_get::<Option<String>, _>("data_backend")?
            .as_deref()
            .map(BuildDataBackend::parse)
            .transpose()?,
        started_at: row.try_get("started_at")?,
        finished_at: row.try_get("finished_at")?,
        cancelled_at: row.try_get("cancelled_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

#[allow(missing_docs)]
impl ExecutionStore {
    /// Pin pre-upgrade builds before accepting work under a changed instance setting.
    pub async fn pin_legacy_data_backends(&self) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE builds SET data_backend = CASE
                WHEN EXISTS (SELECT 1 FROM artifacts a WHERE a.build_id = builds.id AND a.backend = 's3')
                  OR EXISTS (SELECT 1 FROM log_archives l JOIN jobs j ON j.id = l.job_id WHERE j.build_id = builds.id AND l.backend = 's3') THEN 's3'
                WHEN EXISTS (SELECT 1 FROM artifacts a WHERE a.build_id = builds.id AND a.backend = 'local')
                  OR EXISTS (SELECT 1 FROM log_archives l JOIN jobs j ON j.id = l.job_id WHERE j.build_id = builds.id AND l.backend = 'local') THEN 'local'
                WHEN EXISTS (SELECT 1 FROM s3_backend_identity) THEN 's3'
                ELSE 'local' END
             WHERE data_backend IS NULL",
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }
    /// Lock the pipeline row so concurrent starts and promotions share one
    /// serialization point. PostgreSQL's unique constraint remains a backstop.
    pub async fn start_build(&self, input: StartBuild) -> Result<BuildRow, StoreError> {
        let mut tx = self.pool.begin().await?;
        let locked: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM pipelines WHERE project_id = $1 AND name = $2 FOR UPDATE",
        )
        .bind(input.project_id)
        .bind(&input.pipeline_name)
        .fetch_optional(&mut *tx)
        .await?;
        if locked.is_none() {
            return Err(StoreError::NotFound("流水线不存在".into()));
        }
        let active: Option<bool> =
            sqlx::query_scalar("SELECT lifecycle='active' FROM projects WHERE id=$1 FOR SHARE")
                .bind(input.project_id)
                .fetch_optional(&mut *tx)
                .await?;
        if active != Some(true) {
            return Err(StoreError::NotFound("项目不存在或正在删除".into()));
        }
        let number: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(number), 0) + 1 FROM builds WHERE project_id = $1 AND pipeline_name = $2")
            .bind(input.project_id).bind(&input.pipeline_name).fetch_one(&mut *tx).await?;
        let snapshot =
            serde_json::to_string(&input.snapshot).map_err(StoreError::DefinitionJson)?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!("INSERT INTO builds (project_id,pipeline_name,number,status,trigger,trigger_detail,attempt,snapshot,updated_at,data_backend) VALUES ($1,$2,$3,'queued',$4,$5,1,$6,$7,$8) RETURNING {COLUMNS}")))
            .bind(input.project_id).bind(&input.pipeline_name).bind(number).bind(input.trigger.as_str())
            .bind(&input.trigger_detail).bind(snapshot).bind(now_ms()).bind(input.data_backend.as_str()).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        build(row)
    }

    pub async fn build(&self, id: i64) -> Result<Option<BuildRow>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM builds WHERE id = $1"
        )))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .map(build)
        .transpose()
    }

    pub async fn build_by_number(
        &self,
        project_id: i64,
        pipeline: &str,
        number: i64,
    ) -> Result<Option<BuildRow>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM builds WHERE project_id = $1 AND pipeline_name = $2 AND number = $3")))
            .bind(project_id).bind(pipeline).bind(number).fetch_optional(&self.pool).await?.map(build).transpose()
    }

    pub async fn non_terminal_builds(&self) -> Result<Vec<BuildRow>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM builds WHERE status IN ('queued','running') ORDER BY id"
        )))
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(build)
        .collect()
    }

    pub async fn running_build(
        &self,
        project_id: i64,
        pipeline: &str,
    ) -> Result<Option<BuildRow>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM builds WHERE project_id = $1 AND pipeline_name = $2 AND status = 'running' ORDER BY number LIMIT 1")))
            .bind(project_id).bind(pipeline).fetch_optional(&self.pool).await?.map(build).transpose()
    }

    pub async fn oldest_queued_build(
        &self,
        project_id: i64,
        pipeline: &str,
    ) -> Result<Option<BuildRow>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM builds WHERE project_id = $1 AND pipeline_name = $2 AND status = 'queued' ORDER BY number LIMIT 1")))
            .bind(project_id).bind(pipeline).fetch_optional(&self.pool).await?.map(build).transpose()
    }

    pub async fn promote_oldest_build(
        &self,
        project_id: i64,
        pipeline: &str,
        at: i64,
    ) -> Result<Option<BuildRow>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let locked: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM pipelines WHERE project_id = $1 AND name = $2 FOR UPDATE",
        )
        .bind(project_id)
        .bind(pipeline)
        .fetch_optional(&mut *tx)
        .await?;
        if locked.is_none() {
            return Ok(None);
        }
        let row = sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE builds SET status = 'running', started_at = COALESCE(started_at, $3), finished_at = NULL, cancelled_at = NULL, updated_at = $3 WHERE id = (SELECT id FROM builds WHERE project_id = $1 AND pipeline_name = $2 AND status = 'queued' ORDER BY number LIMIT 1) AND NOT EXISTS (SELECT 1 FROM builds WHERE project_id = $1 AND pipeline_name = $2 AND status = 'running') RETURNING {COLUMNS}")))
            .bind(project_id).bind(pipeline).bind(at).fetch_optional(&mut *tx).await?;
        tx.commit().await?;
        row.map(build).transpose()
    }

    pub async fn transition_build(
        &self,
        id: i64,
        to: BuildStatus,
        at: i64,
    ) -> Result<BuildTransition, StoreError> {
        let started = (to == BuildStatus::Running).then_some(at);
        let finished = to.is_terminal().then_some(at);
        let cancelled = (to == BuildStatus::Cancelled).then_some(at);
        let row: Option<(Option<i64>,)> = sqlx::query_as("UPDATE builds SET status = $1, started_at = COALESCE(started_at,$2), finished_at = $3, cancelled_at = $4, updated_at = $5 WHERE id = $6 AND status IN ('queued','running') RETURNING started_at")
            .bind(to.as_str()).bind(started).bind(finished).bind(cancelled).bind(at).bind(id)
            .fetch_optional(&self.pool).await?;
        Ok(BuildTransition {
            changed: row.is_some(),
            terminal_duration_ms: row.and_then(|(started,)| {
                to.is_terminal()
                    .then(|| started.map(|s| at - s).unwrap_or(0))
            }),
        })
    }

    pub async fn rerun_build_from_failed(&self, id: i64) -> Result<Option<BuildRow>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let active: Option<bool> = sqlx::query_scalar(
            "SELECT p.lifecycle='active' FROM projects p JOIN builds b ON b.project_id=p.id
             WHERE b.id=$1 FOR SHARE OF p",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        if active != Some(true) {
            return Ok(None);
        }
        let row = sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE builds SET attempt = attempt + 1, status = 'queued', started_at = NULL, finished_at = NULL, cancelled_at = NULL, updated_at = $1 WHERE id = $2 AND status IN ('failed','cancelled','timeout') RETURNING {COLUMNS}")))
            .bind(now_ms()).bind(id).fetch_optional(&mut *tx).await?;
        tx.commit().await?;
        row.map(build).transpose()
    }

    pub async fn fail_fast_build(
        &self,
        id: i64,
        stage: i32,
        at: i64,
    ) -> Result<Option<i64>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let running: Option<bool> = sqlx::query_scalar(
            "SELECT status IN ('queued','running') FROM builds WHERE id = $1 FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        if running != Some(true) {
            return Ok(None);
        }
        // Match SQLite's fail-fast contract: queued, running and unknown jobs
        // in the failed stage are terminally cancelled. The scheduler still
        // replays cancellation commands for rows that had an Agent assigned.
        sqlx::query("UPDATE jobs SET status = 'cancelled', finished_at = $1, unknown_at = NULL, waiting_detail = NULL WHERE build_id = $2 AND stage_index = $3 AND status IN ('queued','running','unknown')")
            .bind(at).bind(id).bind(stage).execute(&mut *tx).await?;
        sqlx::query("UPDATE jobs SET status = 'skipped', finished_at = $1, unknown_at = NULL, waiting_detail = NULL WHERE build_id = $2 AND stage_index > $3 AND status IN ('queued','running','unknown')")
            .bind(at).bind(id).bind(stage).execute(&mut *tx).await?;
        let row: Option<(Option<i64>,)> = sqlx::query_as("UPDATE builds SET status = 'failed', finished_at = $1, updated_at = $1 WHERE id = $2 AND status IN ('queued','running') RETURNING started_at")
            .bind(at).bind(id).fetch_optional(&mut *tx).await?;
        tx.commit().await?;
        Ok(row.map(|(started,)| started.map(|s| at - s).unwrap_or(0)))
    }

    pub async fn list_builds(
        &self,
        project_id: i64,
        pipeline: Option<&str>,
        status: Option<BuildStatus>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<BuildRow>, StoreError> {
        self.list_build_page(
            project_id,
            pipeline,
            status,
            limit,
            offset,
            pipeline.is_none(),
        )
        .await
    }

    /// Project activity ordering is independent of an optional Pipeline filter.
    pub async fn list_project_builds(
        &self,
        project_id: i64,
        pipeline: Option<&str>,
        status: Option<BuildStatus>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<BuildRow>, StoreError> {
        self.list_build_page(project_id, pipeline, status, limit, offset, true)
            .await
    }

    async fn list_build_page(
        &self,
        project_id: i64,
        pipeline: Option<&str>,
        status: Option<BuildStatus>,
        limit: i64,
        offset: i64,
        project_order: bool,
    ) -> Result<Vec<BuildRow>, StoreError> {
        let mut query = sqlx::QueryBuilder::<sqlx::Postgres>::new(format!(
            "SELECT {COLUMNS} FROM builds WHERE project_id = "
        ));
        query.push_bind(project_id);
        if let Some(pipeline) = pipeline {
            query.push(" AND pipeline_name = ").push_bind(pipeline);
        }
        if let Some(status) = status {
            query.push(" AND status = ").push_bind(status.as_str());
        }
        query
            .push(if project_order {
                " ORDER BY updated_at DESC, id DESC LIMIT "
            } else {
                " ORDER BY number DESC LIMIT "
            })
            .push_bind(limit)
            .push(" OFFSET ")
            .push_bind(offset);
        query
            .build()
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .map(build)
            .collect()
    }

    pub async fn count_builds(
        &self,
        project_id: i64,
        pipeline: Option<&str>,
        status: Option<BuildStatus>,
    ) -> Result<i64, StoreError> {
        let mut query = sqlx::QueryBuilder::<sqlx::Postgres>::new(
            "SELECT COUNT(*) FROM builds WHERE project_id = ",
        );
        query.push_bind(project_id);
        if let Some(pipeline) = pipeline {
            query.push(" AND pipeline_name = ").push_bind(pipeline);
        }
        if let Some(status) = status {
            query.push(" AND status = ").push_bind(status.as_str());
        }
        Ok(query.build_query_scalar().fetch_one(&self.pool).await?)
    }
}
