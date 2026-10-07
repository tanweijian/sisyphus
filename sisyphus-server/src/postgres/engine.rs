//! PostgreSQL build progression. A single scheduler loop calls `drive` and
//! observes Agent status changes; persisted rows are the recovery source.

use sisyphus_store::postgres::ExecutionStore;
use std::collections::HashMap;

use sisyphus_model::{
    pipeline::{Job, Pipeline, Revision, Stage},
    validate::BuildSnapshot,
};
use sisyphus_store::{
    PostgresStore,
    database::{StoreError, now_ms},
    execution::{
        builds::{BuildDataBackend, BuildRow, BuildStatus, StartBuild, TriggerSource},
        jobs::{JobRow, JobStatus, NewJob},
    },
    projects::repository::Project,
};

use crate::engine::TriggerDetail;
use crate::engine::spec;
use crate::engine::spec::AssembleInput;
use crate::engine::spec::ResolvedJobSpec;
use crate::security::MasterKey;
use crate::security::load_master_key;

#[derive(Clone)]
pub(crate) struct PgEngine {
    store: PostgresStore,
    master_key_path: std::path::PathBuf,
    build_data_backend: BuildDataBackend,
    events: Option<crate::events::EventBus>,
}

struct DriveContext<'a> {
    execution: &'a ExecutionStore,
    build: &'a BuildRow,
    snapshot: &'a BuildSnapshot,
    project: &'a Project,
    detail: &'a TriggerDetail,
    params: &'a HashMap<String, String>,
    key: &'a MasterKey,
}

impl PgEngine {
    pub(crate) fn new(
        store: PostgresStore,
        master_key_path: std::path::PathBuf,
        build_data_backend: BuildDataBackend,
    ) -> Self {
        Self {
            store,
            master_key_path,
            build_data_backend,
            events: None,
        }
    }

    pub(crate) fn with_events(mut self, events: crate::events::EventBus) -> Self {
        self.events = Some(events);
        self
    }

    async fn publish_status(&self, id: i64, status: BuildStatus) -> Result<(), StoreError> {
        let Some(events) = &self.events else {
            return Ok(());
        };
        if let Some(build) = self.execution().build(id).await?
            && let Some(project) = self
                .store
                .business_management()
                .get_project_by_id(build.project_id)
                .await?
        {
            events.publish(crate::events::Event::BuildStatus {
                build_id: id,
                project_name: project.name,
                pipeline_name: build.pipeline_name,
                number: build.number,
                status,
                attempt: build.attempt,
            });
        }
        Ok(())
    }

    fn execution(&self) -> sisyphus_store::postgres::ExecutionStore {
        self.store.execution()
    }

    async fn transition(&self, id: i64, status: BuildStatus, at: i64) -> Result<(), StoreError> {
        let result = self.execution().transition_build(id, status, at).await?;
        if let Some(duration) = result.terminal_duration_ms {
            crate::metrics::record_build_terminal(status.as_str(), duration);
        }
        if result.changed
            && let Err(error) = self.publish_status(id, status).await
        {
            tracing::warn!(id, %error, "构建状态通知跳过，不改变已保存的构建状态");
        }
        Ok(())
    }
    async fn fail_fast(&self, id: i64, stage: i32, at: i64) -> Result<(), StoreError> {
        if let Some(duration) = self.execution().fail_fast_build(id, stage, at).await? {
            crate::metrics::record_build_terminal("failed", duration);
            if let Err(error) = self.publish_status(id, BuildStatus::Failed).await {
                tracing::warn!(id, %error, "构建状态通知跳过，不改变已保存的构建状态");
            }
        }
        Ok(())
    }

    fn master_key(&self) -> Result<MasterKey, StoreError> {
        load_master_key(&self.master_key_path)
            .map_err(|error| StoreError::InvalidStoredValue(error.to_string()))
    }

    pub(crate) async fn start(
        &self,
        project_name: &str,
        pipeline_name: &str,
        trigger: TriggerSource,
        detail: TriggerDetail,
    ) -> Result<BuildRow, StoreError> {
        let management = self.store.business_management();
        let project = management
            .get_project_by_name(project_name)
            .await?
            .ok_or_else(|| StoreError::NotFound(format!("项目 {project_name} 不存在")))?;
        let stored = management
            .get_pipeline(project_name, pipeline_name)
            .await?
            .ok_or_else(|| StoreError::NotFound(format!("pipeline {pipeline_name} 不存在")))?;
        let pipeline: Pipeline =
            serde_json::from_str(&stored.definition).map_err(StoreError::DefinitionJson)?;
        self.execution()
            .start_build(StartBuild {
                project_id: project.id,
                pipeline_name: pipeline_name.into(),
                trigger,
                trigger_detail: serde_json::to_string(&detail)
                    .map_err(StoreError::DefinitionJson)?,
                snapshot: BuildSnapshot::new(
                    pipeline,
                    Revision {
                        number: stored.revision,
                        operator: stored.operator,
                        at_ms: stored.updated_at,
                    },
                ),
                data_backend: self.build_data_backend,
            })
            .await
    }

    pub(crate) async fn cancel(&self, id: i64) -> Result<Option<BuildRow>, StoreError> {
        let execution = self.execution();
        let Some(build) = execution.build(id).await? else {
            return Ok(None);
        };
        if build.status.is_terminal() {
            return Ok(Some(build));
        }
        let at = now_ms();
        self.transition(id, BuildStatus::Cancelled, at).await?;
        execution.cancel_queued_jobs(id, at).await?;
        execution.build(id).await
    }

    pub(super) async fn on_job_terminal(&self, job: &JobRow) -> Result<(), StoreError> {
        let execution = self.execution();
        if job.status.is_failure() && !job.allow_failure {
            if job.attempt <= job.retry_count && execution.next_job_attempt(job.id).await?.is_some()
            {
                return Ok(());
            }
            self.fail_fast(job.build_id, job.stage_index, now_ms())
                .await?;
        } else {
            self.drive(job.build_id).await?;
        }
        Ok(())
    }

    pub(crate) async fn drive(&self, id: i64) -> Result<(), StoreError> {
        let execution = self.execution();
        let Some(mut build) = execution.build(id).await? else {
            return Ok(());
        };
        if build.status == BuildStatus::Queued
            && let Some(promoted) = execution
                .promote_oldest_build(build.project_id, &build.pipeline_name, now_ms())
                .await?
        {
            build = promoted;
        }
        if build.status != BuildStatus::Running {
            return Ok(());
        }
        let snapshot: BuildSnapshot = match serde_json::from_str(&build.snapshot) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                return self
                    .fail_build_defensively(&build, &error.to_string())
                    .await;
            }
        };
        let management = self.store.business_management();
        let Some(project) = management.get_project_by_id(build.project_id).await? else {
            return self
                .fail_build_defensively(&build, "构建属主项目不存在")
                .await;
        };
        let detail: TriggerDetail = match serde_json::from_str(&build.trigger_detail) {
            Ok(detail) => detail,
            Err(error) => {
                return self
                    .fail_build_defensively(&build, &format!("触发上下文损坏：{error}"))
                    .await;
            }
        };
        let params = merged_params(&snapshot, &detail);
        let scm = spec::scm_context(&project, &detail);
        let key = self.master_key()?;
        let ctx = DriveContext {
            execution: &execution,
            build: &build,
            snapshot: &snapshot,
            project: &project,
            detail: &detail,
            params: &params,
            key: &key,
        };

        loop {
            if execution
                .build(build.id)
                .await?
                .is_none_or(|row| row.status != BuildStatus::Running)
            {
                return Ok(());
            }
            let rows = execution.jobs_by_build(build.id).await?;
            // A terminal report can be persisted just before the server exits.
            // Reconstruct its retry or fail-fast decision before opening a later stage.
            if let Some(row) = latest_jobs(&rows).into_iter().find(|row| {
                row.attempt >= build.attempt && !row.allow_failure && row.status.is_failure()
            }) {
                if row.attempt <= row.retry_count {
                    execution.next_job_attempt(row.id).await?;
                } else {
                    self.fail_fast(build.id, row.stage_index, now_ms()).await?;
                }
                return Ok(());
            }
            let current = snapshot
                .pipeline
                .stages
                .iter()
                .enumerate()
                .find_map(|(index, stage)| {
                    let stage_rows: Vec<_> = rows
                        .iter()
                        .filter(|row| row.stage_index == index as i32)
                        .collect();
                    let missing = stage.jobs.iter().any(|job| {
                        stage_rows
                            .iter()
                            .filter(|row| row.name == job.name)
                            .max_by_key(|row| row.attempt)
                            .is_none_or(|latest| {
                                latest.attempt < build.attempt
                                    && latest.status != JobStatus::Succeeded
                            })
                    });
                    (missing || stage_rows.iter().any(|row| !row.status.is_terminal()))
                        .then_some(index)
                });
            let Some(index) = current else {
                let latest = latest_jobs(&rows);
                if let Some(stage) = latest
                    .iter()
                    .filter(|row| !row.allow_failure && row.status.is_failure())
                    .map(|row| row.stage_index)
                    .min()
                {
                    self.fail_fast(build.id, stage, now_ms()).await?;
                } else {
                    self.transition(build.id, BuildStatus::Succeeded, now_ms())
                        .await?;
                }
                return Ok(());
            };
            let stage = &snapshot.pipeline.stages[index];
            let stage_rows: Vec<_> = rows
                .iter()
                .filter(|row| row.stage_index == index as i32)
                .collect();
            let stage_pass = stage.when.as_deref().is_none_or(|when| {
                let env = spec::var_env(&build, &project, stage, None, &scm, &params);
                spec::eval_when(when, &env, "", &stage.name)
            });
            let mut spawned = false;
            for job in &stage.jobs {
                let latest = stage_rows
                    .iter()
                    .filter(|row| row.name == job.name)
                    .max_by_key(|row| row.attempt);
                if latest.is_none_or(|row| {
                    row.attempt < build.attempt && row.status != JobStatus::Succeeded
                }) {
                    self.spawn(&ctx, index, stage, job, stage_pass).await?;
                    spawned = true;
                    if execution
                        .build(build.id)
                        .await?
                        .is_none_or(|row| row.status != BuildStatus::Running)
                    {
                        return Ok(());
                    }
                }
            }
            if spawned {
                continue;
            }
            // Existing queued rows can be left after a restart or retry. The
            // scheduler dispatches only rows with a resolved spec.
            for row in stage_rows
                .into_iter()
                .filter(|row| row.status == JobStatus::Queued && row.spec_json.is_none())
            {
                let Some(job) = stage.jobs.iter().find(|job| job.name == row.name) else {
                    execution
                        .transition_job(
                            row.id,
                            JobStatus::Failed,
                            None,
                            Some("任务定义与快照失配"),
                            now_ms(),
                            None,
                        )
                        .await?;
                    self.fail_fast(build.id, index as i32, now_ms()).await?;
                    return Ok(());
                };
                if !self.job_condition_passes(&ctx, stage, job) {
                    execution
                        .transition_job(row.id, JobStatus::Skipped, None, None, now_ms(), None)
                        .await?;
                    continue;
                }
                let resolved = self.assemble(&ctx, index, stage, job).await?;
                match resolved {
                    Ok(spec) => {
                        let json =
                            serde_json::to_string(&spec).map_err(StoreError::DefinitionJson)?;
                        execution.set_job_spec(row.id, &json).await?;
                    }
                    Err(reason) => {
                        execution
                            .transition_job(
                                row.id,
                                JobStatus::Failed,
                                None,
                                Some(&reason),
                                now_ms(),
                                None,
                            )
                            .await?;
                        self.fail_fast(build.id, index as i32, now_ms()).await?;
                        return Ok(());
                    }
                }
            }
            return Ok(());
        }
    }

    async fn fail_build_defensively(
        &self,
        build: &BuildRow,
        reason: &str,
    ) -> Result<(), StoreError> {
        tracing::error!(build_id=build.id, %reason, "PostgreSQL build data is invalid");
        let execution = self.execution();
        let at = now_ms();
        self.transition(build.id, BuildStatus::Failed, at).await?;
        execution.cancel_queued_jobs(build.id, at).await?;
        Ok(())
    }

    async fn assemble(
        &self,
        ctx: &DriveContext<'_>,
        index: usize,
        stage: &Stage,
        job: &Job,
    ) -> Result<Result<ResolvedJobSpec, String>, StoreError> {
        let names: Vec<&str> = job.secrets.iter().map(String::as_str).collect();
        let ciphertexts = self
            .store
            .business_management()
            .secret_ciphertexts(ctx.project.id, &names)
            .await?;
        Ok(spec::assemble(&AssembleInput {
            build: ctx.build,
            snapshot: ctx.snapshot,
            stage_index: index,
            stage,
            job,
            project: ctx.project,
            trigger: ctx.detail,
            params: ctx.params,
            secret_ciphertexts: &ciphertexts,
            master_key: ctx.key,
        })
        .map_err(|error| error.to_string()))
    }

    fn job_condition_passes(&self, ctx: &DriveContext<'_>, stage: &Stage, job: &Job) -> bool {
        job.when.as_deref().is_none_or(|when| {
            let scm = spec::scm_context(ctx.project, ctx.detail);
            let env = spec::var_env(ctx.build, ctx.project, stage, Some(job), &scm, ctx.params);
            spec::eval_when(when, &env, &job.name, &stage.name)
        })
    }

    async fn spawn(
        &self,
        ctx: &DriveContext<'_>,
        index: usize,
        stage: &Stage,
        job: &Job,
        stage_pass: bool,
    ) -> Result<(), StoreError> {
        let passes = stage_pass && self.job_condition_passes(ctx, stage, job);
        let resolved = if passes {
            Some(self.assemble(ctx, index, stage, job).await?)
        } else {
            None
        };
        let spec_json = resolved
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .map(|spec| serde_json::to_string(spec).map_err(StoreError::DefinitionJson))
            .transpose()?;
        let labels = resolved
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .map(|spec| spec.labels.clone())
            .unwrap_or_default();
        let Some(row) = ctx
            .execution
            .insert_job(NewJob {
                build_id: ctx.build.id,
                stage_index: index as i32,
                name: job.name.clone(),
                attempt: ctx.build.attempt,
                spec_json,
                agent_id: None,
                labels,
                timeout_minutes: job.timeout_minutes as i32,
                retry_count: job.retry_count as i32,
                allow_failure: job.allow_failure,
            })
            .await?
        else {
            return Ok(());
        };
        if !passes {
            ctx.execution
                .transition_job(row.id, JobStatus::Skipped, None, None, now_ms(), None)
                .await?;
        } else if let Some(Err(reason)) = resolved {
            ctx.execution
                .transition_job(
                    row.id,
                    JobStatus::Failed,
                    None,
                    Some(&reason),
                    now_ms(),
                    None,
                )
                .await?;
            self.fail_fast(ctx.build.id, index as i32, now_ms()).await?;
        }
        Ok(())
    }
}

fn merged_params(snapshot: &BuildSnapshot, detail: &TriggerDetail) -> HashMap<String, String> {
    let mut params = HashMap::new();
    for parameter in &snapshot.pipeline.parameters {
        if let Some(default) = &parameter.default {
            params.insert(parameter.name.clone(), default.as_str());
        }
    }
    for override_ in &detail.params {
        params.insert(override_.name.clone(), override_.value.clone());
    }
    params
}

fn latest_jobs(rows: &[JobRow]) -> Vec<&JobRow> {
    let mut latest = HashMap::new();
    for row in rows {
        let key = (row.stage_index, row.name.as_str());
        if latest
            .get(&key)
            .is_none_or(|prior: &&JobRow| prior.attempt < row.attempt)
        {
            latest.insert(key, row);
        }
    }
    latest.into_values().collect()
}
