use sqlx::{Row, postgres::PgRow};

use super::ExecutionStore;
use crate::{
    database::StoreError,
    execution::jobs::{DependencyState, JobRow, JobStatus, NewJob},
};

const COLUMNS: &str = "id, build_id, stage_index, name, status, attempt, spec_json, agent_id, labels, timeout_minutes, retry_count, allow_failure, started_at, finished_at, exit_code, detail, unknown_at, waiting_detail";

fn job(row: PgRow) -> Result<JobRow, StoreError> {
    Ok(JobRow {
        id: row.try_get("id")?,
        build_id: row.try_get("build_id")?,
        stage_index: row.try_get("stage_index")?,
        name: row.try_get("name")?,
        status: JobStatus::parse(&row.try_get::<String, _>("status")?)?,
        attempt: row.try_get("attempt")?,
        spec_json: row.try_get("spec_json")?,
        agent_id: row.try_get("agent_id")?,
        labels: row.try_get("labels")?,
        timeout_minutes: row.try_get("timeout_minutes")?,
        retry_count: row.try_get("retry_count")?,
        allow_failure: row.try_get("allow_failure")?,
        started_at: row.try_get("started_at")?,
        finished_at: row.try_get("finished_at")?,
        exit_code: row.try_get("exit_code")?,
        detail: row.try_get("detail")?,
        unknown_at: row.try_get("unknown_at")?,
        waiting_detail: row.try_get("waiting_detail")?,
    })
}

#[allow(missing_docs)]
impl ExecutionStore {
    pub async fn insert_job(&self, input: NewJob) -> Result<Option<JobRow>, StoreError> {
        let labels = serde_json::to_string(&input.labels).map_err(StoreError::DefinitionJson)?;
        let mut tx = self.pool.begin().await?;
        let running: Option<bool> =
            sqlx::query_scalar("SELECT status = 'running' FROM builds WHERE id = $1 FOR UPDATE")
                .bind(input.build_id)
                .fetch_optional(&mut *tx)
                .await?;
        if running != Some(true) {
            return Ok(None);
        }
        let inserted = sqlx::query(sqlx::AssertSqlSafe(format!("INSERT INTO jobs (build_id,stage_index,name,status,attempt,spec_json,agent_id,labels,timeout_minutes,retry_count,allow_failure) VALUES ($1,$2,$3,'queued',$4,$5,$6,$7,$8,$9,$10) ON CONFLICT (build_id,stage_index,name,attempt) DO NOTHING RETURNING {COLUMNS}")))
            .bind(input.build_id).bind(input.stage_index).bind(&input.name).bind(input.attempt)
            .bind(&input.spec_json).bind(input.agent_id).bind(labels).bind(input.timeout_minutes)
            .bind(input.retry_count).bind(input.allow_failure).fetch_optional(&mut *tx).await?;
        let row = match inserted {
            Some(row) => row,
            None => sqlx::query(sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM jobs WHERE build_id = $1 AND stage_index = $2 AND name = $3 AND attempt = $4")))
                .bind(input.build_id).bind(input.stage_index).bind(&input.name).bind(input.attempt)
                .fetch_one(&mut *tx).await?,
        };
        tx.commit().await?;
        job(row).map(Some)
    }

    pub async fn job(&self, id: i64) -> Result<Option<JobRow>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM jobs WHERE id = $1"
        )))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .map(job)
        .transpose()
    }

    pub async fn jobs_by_build(&self, build_id: i64) -> Result<Vec<JobRow>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM jobs WHERE build_id = $1 ORDER BY stage_index,id"
        )))
        .bind(build_id)
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(job)
        .collect()
    }

    pub async fn queued_jobs_by_build(&self, build_id: i64) -> Result<Vec<JobRow>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM jobs WHERE build_id = $1 AND status = 'queued' ORDER BY stage_index,id")))
            .bind(build_id).fetch_all(&self.pool).await?.into_iter().map(job).collect()
    }

    pub async fn pending_jobs(&self) -> Result<Vec<JobRow>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM jobs WHERE status = 'queued' AND spec_json IS NOT NULL ORDER BY build_id,id")))
            .fetch_all(&self.pool).await?.into_iter().map(job).collect()
    }

    pub async fn set_job_spec(&self, id: i64, spec: &str) -> Result<bool, StoreError> {
        Ok(
            sqlx::query("UPDATE jobs SET spec_json = $1 WHERE id = $2 AND status = 'queued'")
                .bind(spec)
                .bind(id)
                .execute(&self.pool)
                .await?
                .rows_affected()
                > 0,
        )
    }

    pub async fn transition_job(
        &self,
        id: i64,
        to: JobStatus,
        exit_code: Option<i32>,
        detail: Option<&str>,
        at: i64,
        expected_agent: Option<i64>,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query("UPDATE jobs SET status = $1, started_at = COALESCE(started_at,$2), finished_at = $3, exit_code = COALESCE($4,exit_code), detail = COALESCE($5,detail), unknown_at = CASE WHEN $1 = 'unknown' THEN $6 WHEN $1 = 'running' THEN NULL ELSE unknown_at END, waiting_detail = CASE WHEN $1 = 'running' THEN NULL ELSE waiting_detail END WHERE id = $7 AND status IN ('queued','running','unknown') AND ($8::BIGINT IS NULL OR agent_id = $8)")
            .bind(to.as_str()).bind((to == JobStatus::Running).then_some(at)).bind(to.is_terminal().then_some(at))
            .bind(exit_code).bind(detail).bind(at).bind(id).bind(expected_agent).execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn next_job_attempt(&self, id: i64) -> Result<Option<JobRow>, StoreError> {
        let row = self
            .job(id)
            .await?
            .ok_or_else(|| StoreError::NotFound("任务不存在".into()))?;
        if !row.status.is_failure() {
            return Ok(None);
        }
        self.insert_job(NewJob {
            build_id: row.build_id,
            stage_index: row.stage_index,
            name: row.name,
            attempt: row.attempt + 1,
            spec_json: row.spec_json,
            agent_id: None,
            labels: serde_json::from_str(&row.labels).map_err(StoreError::DefinitionJson)?,
            timeout_minutes: row.timeout_minutes,
            retry_count: row.retry_count,
            allow_failure: row.allow_failure,
        })
        .await
    }

    pub async fn active_jobs_by_agent(&self, id: i64) -> Result<i64, StoreError> {
        Ok(sqlx::query_scalar(
            "SELECT COUNT(*) FROM jobs WHERE agent_id = $1 AND status IN ('running','unknown')",
        )
        .bind(id)
        .fetch_one(&self.pool)
        .await?)
    }

    /// Lock the Agent row while reserving a slot and moving the job to running.
    pub async fn dispatch_job(&self, id: i64, agent_id: i64, at: i64) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await?;
        let running: Option<bool> = sqlx::query_scalar("SELECT b.status = 'running' FROM builds b JOIN jobs j ON j.build_id = b.id WHERE j.id = $1 FOR UPDATE OF b")
            .bind(id).fetch_optional(&mut *tx).await?;
        if running != Some(true) {
            return Ok(false);
        }
        let agent: Option<(bool, bool, i32)> = sqlx::query_as(
            "SELECT online,disabled,max_concurrency FROM agents WHERE id = $1 FOR UPDATE",
        )
        .bind(agent_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((true, false, capacity)) = agent else {
            return Ok(false);
        };
        let occupied: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM jobs WHERE agent_id = $1 AND status IN ('running','unknown')",
        )
        .bind(agent_id)
        .fetch_one(&mut *tx)
        .await?;
        if occupied >= i64::from(capacity) {
            return Ok(false);
        }
        let result = sqlx::query("UPDATE jobs SET status = 'running', agent_id = $1, started_at = COALESCE(started_at,$2), finished_at = NULL, unknown_at = NULL, waiting_detail = NULL WHERE id = $3 AND status = 'queued'")
            .bind(agent_id).bind(at).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn revert_job_to_queued(
        &self,
        id: i64,
        agent_id: i64,
    ) -> Result<Option<JobRow>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let running: Option<bool> = sqlx::query_scalar("SELECT b.status = 'running' FROM builds b JOIN jobs j ON j.build_id = b.id WHERE j.id = $1 FOR UPDATE OF b")
            .bind(id).fetch_optional(&mut *tx).await?;
        if running != Some(true) {
            return Ok(None);
        }
        let row = sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE jobs SET status = 'queued', agent_id = NULL, started_at = NULL, unknown_at = NULL, waiting_detail = NULL WHERE id = $1 AND agent_id = $2 AND status IN ('running','unknown') RETURNING {COLUMNS}")))
            .bind(id).bind(agent_id).fetch_optional(&mut *tx).await?;
        tx.commit().await?;
        row.map(job).transpose()
    }

    pub async fn set_job_waiting(&self, id: i64, detail: Option<&str>) -> Result<bool, StoreError> {
        Ok(
            sqlx::query("UPDATE jobs SET waiting_detail = $1 WHERE id = $2")
                .bind(detail)
                .bind(id)
                .execute(&self.pool)
                .await?
                .rows_affected()
                > 0,
        )
    }

    pub async fn timeout_jobs(&self, at: i64) -> Result<Vec<JobRow>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM jobs WHERE status = 'running' AND timeout_minutes > 0 AND started_at IS NOT NULL AND ($1 - started_at) / 60000 >= timeout_minutes ORDER BY id")))
            .bind(at).fetch_all(&self.pool).await?.into_iter().map(job).collect()
    }

    pub async fn unknown_jobs(&self) -> Result<Vec<JobRow>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM jobs WHERE status = 'unknown' ORDER BY unknown_at,id"
        )))
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(job)
        .collect()
    }

    pub async fn mark_orphan_failed(&self, id: i64, at: i64) -> Result<bool, StoreError> {
        Ok(sqlx::query("UPDATE jobs SET status = 'failed', finished_at = $1, detail = COALESCE(detail,'orphan 宽限超时：Agent 未恢复') WHERE id = $2 AND status = 'unknown'")
            .bind(at).bind(id).execute(&self.pool).await?.rows_affected() > 0)
    }

    pub async fn cancel_queued_jobs(&self, build_id: i64, at: i64) -> Result<u64, StoreError> {
        Ok(sqlx::query("UPDATE jobs SET status = 'cancelled', finished_at = $1, detail = COALESCE(detail,'build 取消') WHERE build_id = $2 AND status = 'queued'")
            .bind(at).bind(build_id).execute(&self.pool).await?.rows_affected())
    }

    pub async fn in_flight_jobs_by_build(&self, build_id: i64) -> Result<Vec<JobRow>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM jobs WHERE build_id = $1 AND status IN ('running','unknown') ORDER BY id")))
            .bind(build_id).fetch_all(&self.pool).await?.into_iter().map(job).collect()
    }

    pub async fn in_flight_jobs_by_agent(&self, agent_id: i64) -> Result<Vec<JobRow>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM jobs WHERE agent_id = $1 AND status IN ('running','unknown') ORDER BY id")))
            .bind(agent_id).fetch_all(&self.pool).await?.into_iter().map(job).collect()
    }

    pub async fn agent_offline_to_unknown(
        &self,
        agent_id: i64,
        at: i64,
    ) -> Result<u64, StoreError> {
        Ok(sqlx::query("UPDATE jobs SET status = 'unknown', unknown_at = $1, detail = COALESCE(detail,'agent 离线') WHERE agent_id = $2 AND status = 'running'")
            .bind(at).bind(agent_id).execute(&self.pool).await?.rows_affected())
    }

    pub async fn in_flight_agent_to_queued(&self, agent_id: i64) -> Result<u64, StoreError> {
        Ok(sqlx::query("UPDATE jobs SET status = 'queued', agent_id = NULL, started_at = NULL, unknown_at = NULL, waiting_detail = NULL WHERE agent_id = $1 AND status IN ('running','unknown')")
            .bind(agent_id).execute(&self.pool).await?.rows_affected())
    }

    pub async fn pending_cancels(
        &self,
        agent_id: Option<i64>,
        build_id: Option<i64>,
    ) -> Result<Vec<JobRow>, StoreError> {
        let mut query = sqlx::QueryBuilder::<sqlx::Postgres>::new(
            "SELECT j.id,j.build_id,j.stage_index,j.name,j.status,j.attempt,j.spec_json,j.agent_id,j.labels,j.timeout_minutes,j.retry_count,j.allow_failure,j.started_at,j.finished_at,j.exit_code,j.detail,j.unknown_at,j.waiting_detail FROM jobs j JOIN builds b ON b.id = j.build_id WHERE b.status IN ('cancelled','failed') AND j.status IN ('running','unknown') AND j.agent_id IS NOT NULL",
        );
        if let Some(agent_id) = agent_id {
            query.push(" AND j.agent_id = ").push_bind(agent_id);
        }
        if let Some(build_id) = build_id {
            query.push(" AND j.build_id = ").push_bind(build_id);
        }
        query.push(" ORDER BY j.id");
        query
            .build()
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .map(job)
            .collect()
    }

    /// Resolve declared downloads against successful source attempts and published metadata.
    pub async fn artifact_dependency_state(
        &self,
        job: &JobRow,
    ) -> Result<DependencyState, StoreError> {
        let downloads = job
            .spec_json
            .as_deref()
            .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
            .and_then(|value| value.get("artifact_downloads").cloned())
            .and_then(|value| value.as_array().cloned())
            .unwrap_or_default();
        for download in downloads {
            let (Some(source_name), Some(name)) = (
                download.get("job").and_then(|value| value.as_str()),
                download.get("name").and_then(|value| value.as_str()),
            ) else {
                continue;
            };
            let sources: Vec<(i64, i32, String)> = sqlx::query_as(
                "SELECT id,attempt,status FROM jobs WHERE build_id=$1 AND name=$2 ORDER BY attempt DESC")
                .bind(job.build_id).bind(source_name).fetch_all(&self.pool).await?;
            if sources.is_empty() {
                return Ok(DependencyState::Failed(format!(
                    "来源任务 {source_name} 不存在"
                )));
            }
            let mut pending = false;
            let mut ready = false;
            for (source_id, attempt, status) in sources {
                let exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM artifacts WHERE build_id=$1 AND job_id=$2 AND attempt=$3 AND name=$4 AND state='ready')
                        OR EXISTS(SELECT 1 FROM artifact_sets WHERE build_id=$1 AND job_id=$2 AND attempt=$3 AND name=$4 AND state='ready')")
                    .bind(job.build_id).bind(source_id).bind(attempt).bind(name)
                    .fetch_one(&self.pool).await?;
                if status == "succeeded" && exists {
                    ready = true;
                    break;
                }
                if matches!(status.as_str(), "queued" | "running" | "unknown") {
                    pending = true;
                }
            }
            if !ready {
                return Ok(if pending {
                    DependencyState::Pending
                } else {
                    DependencyState::Failed(format!(
                        "依赖产物尚未 ready：任务 {source_name} 的产物 {name}"
                    ))
                });
            }
        }
        Ok(DependencyState::Ready)
    }
}
