//! Pipeline definitions, build execution, triggers and overview application capability.

use std::{path::PathBuf, sync::Arc};

use crate::database_runtime::postgres_engine::PgEngine;
use crate::{
    config::LogArchiveBackend,
    engine::{Engine, StartBuildInput, TriggerDetail},
};
use sisyphus_model::{
    pipeline::{Pipeline, Revision},
    role::Role,
};
use sisyphus_store::{
    PostgresStore, SqliteStore,
    database::StoreError,
    execution::{BuildRow, BuildStatus, JobRow, TriggerSource},
    projects::{
        pipelines::{PipelineListItem, StoredPipeline},
        repository::Project,
    },
    snapshot::{RECENT_BUILDS_LIMIT, RecentBuild, Snapshot},
    triggers::{TriggerInput, TriggerKind, TriggerRow},
};

#[derive(Debug)]
pub(crate) enum Error {
    Definition(Vec<sisyphus_model::validate::ValidationError>),
    NotFound(String),
    Conflict(String),
    Precondition(String),
    Unavailable,
    Storage,
    TriggerSpec(crate::trigger::SpecError),
    MissingCronSpec,
    NoScmPoll,
}

impl From<StoreError> for Error {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::InvalidDefinition(errors) => Self::Definition(errors),
            StoreError::NotFound(message) => Self::NotFound(message),
            StoreError::Conflict(message) | StoreError::Unique(message) => Self::Conflict(message),
            StoreError::PreconditionFailed(message) => Self::Precondition(message),
            other => {
                tracing::error!(%other, "执行应用失败");
                Self::Storage
            }
        }
    }
}

#[derive(Clone)]
enum Backend {
    Sqlite {
        store: SqliteStore,
        engine: Engine,
    },
    Postgres {
        store: Arc<tokio::sync::RwLock<Option<PostgresStore>>>,
        master_key_path: PathBuf,
        data_backend: LogArchiveBackend,
    },
}

/// Narrow capability shared by HTTP and the existing orchestration engines.
#[derive(Clone)]
pub(crate) struct Application {
    backend: Backend,
    poll_interval_minutes: i64,
}

pub(crate) struct BuildPage {
    pub rows: Vec<BuildRow>,
    pub total: i64,
}
pub(crate) struct BuildDetail {
    pub build: BuildRow,
    pub jobs: Vec<JobRow>,
}
pub(crate) struct Overview {
    pub snapshot: Snapshot,
    pub recent: Vec<RecentBuild>,
}
pub(crate) struct PipelineStats {
    pub window: i64,
    pub total_builds: i64,
    pub terminal_count: i64,
    pub succeeded_count: i64,
    pub success_rate: Option<f64>,
    pub avg_duration_ms: Option<i64>,
    pub latest_build: Option<BuildRow>,
}

pub(crate) enum TriggerSpecInput {
    Cron(Option<String>),
    Poll(Option<i64>),
}

impl Application {
    pub(crate) fn sqlite(store: SqliteStore, engine: Engine, poll_interval_minutes: i64) -> Self {
        Self {
            backend: Backend::Sqlite { store, engine },
            poll_interval_minutes,
        }
    }
    pub(crate) fn postgres(
        store: Arc<tokio::sync::RwLock<Option<PostgresStore>>>,
        master_key_path: PathBuf,
        data_backend: LogArchiveBackend,
        poll_interval_minutes: i64,
    ) -> Self {
        Self {
            backend: Backend::Postgres {
                store,
                master_key_path,
                data_backend,
            },
            poll_interval_minutes,
        }
    }
    async fn postgres_store(&self) -> Result<PostgresStore, Error> {
        let Backend::Postgres { store, .. } = &self.backend else {
            unreachable!()
        };
        store.read().await.clone().ok_or(Error::Unavailable)
    }
    fn postgres_engine(&self, store: PostgresStore) -> PgEngine {
        let Backend::Postgres {
            master_key_path,
            data_backend,
            ..
        } = &self.backend
        else {
            unreachable!()
        };
        PgEngine::new(store, master_key_path.clone(), *data_backend)
    }
    /// Return the project and membership; the transport declares the required permission.
    pub(crate) async fn project_role(
        &self,
        name: &str,
        user_id: i64,
        is_admin: bool,
    ) -> Result<Option<(Project, Role)>, Error> {
        let (project, role) = match &self.backend {
            Backend::Sqlite { store, .. } => {
                let Some(project) = store.projects().get_by_name(name).await? else {
                    return Ok(None);
                };
                let role = if is_admin {
                    Some(Role::Admin)
                } else {
                    store.members().role_of(project.id, user_id).await?
                };
                (project, role)
            }
            Backend::Postgres { .. } => {
                let management = self.postgres_store().await?.business_management();
                let Some(project) = management.get_project_by_name(name).await? else {
                    return Ok(None);
                };
                let role = if is_admin {
                    Some(Role::Admin)
                } else {
                    management.role_of(project.id, user_id).await?
                };
                (project, role)
            }
        };
        Ok(role.map(|role| (project, role)))
    }
    pub(crate) async fn pipelines(
        &self,
        is_admin: bool,
        user_id: i64,
    ) -> Result<Vec<PipelineListItem>, Error> {
        Ok(match &self.backend {
            Backend::Sqlite { store, .. } => {
                store.pipelines().list_visible(is_admin, user_id).await?
            }
            Backend::Postgres { .. } => {
                self.postgres_store()
                    .await?
                    .business_management()
                    .list_pipelines(is_admin, user_id)
                    .await?
            }
        })
    }
    pub(crate) async fn definition(
        &self,
        project: &str,
        pipeline: &str,
    ) -> Result<StoredPipeline, Error> {
        let stored = match &self.backend {
            Backend::Sqlite { store, .. } => store.pipelines().get(project, pipeline).await?,
            Backend::Postgres { .. } => {
                self.postgres_store()
                    .await?
                    .business_management()
                    .get_pipeline(project, pipeline)
                    .await?
            }
        };
        stored.ok_or_else(|| Error::NotFound(format!("pipeline {project}/{pipeline} 不存在")))
    }
    pub(crate) async fn save_definition(
        &self,
        project: &str,
        pipeline: &str,
        definition: &Pipeline,
        operator: &str,
        create_only: bool,
    ) -> Result<Revision, Error> {
        Ok(match &self.backend {
            Backend::Sqlite { store, .. } => {
                let repo = store.pipelines();
                if create_only {
                    repo.create_if_absent(project, pipeline, definition, operator)
                        .await?
                } else {
                    repo.save(project, pipeline, definition, operator).await?
                }
            }
            Backend::Postgres { .. } => {
                let repo = self.postgres_store().await?.business_management();
                if create_only {
                    repo.create_pipeline_if_absent(project, pipeline, definition, operator)
                        .await?
                } else {
                    repo.save_pipeline(project, pipeline, definition, operator)
                        .await?
                }
            }
        })
    }
    pub(crate) async fn build(
        &self,
        project_id: i64,
        pipeline: &str,
        number: i64,
    ) -> Result<BuildRow, Error> {
        let row = match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .builds()
                    .get_by_number(project_id, pipeline, number)
                    .await?
            }
            Backend::Postgres { .. } => {
                self.postgres_store()
                    .await?
                    .execution()
                    .build_by_number(project_id, pipeline, number)
                    .await?
            }
        };
        row.ok_or_else(|| Error::NotFound(format!("构建 #{number} 不存在")))
    }
    pub(crate) async fn builds(
        &self,
        project_id: i64,
        pipeline: Option<&str>,
        status: Option<BuildStatus>,
        limit: i64,
        offset: i64,
        project_order: bool,
    ) -> Result<BuildPage, Error> {
        let (rows, total) = match &self.backend {
            Backend::Sqlite { store, .. } => {
                let repo = store.builds();
                if project_order {
                    (
                        repo.list_project_page(project_id, pipeline, status, limit, offset)
                            .await?,
                        repo.count_project(project_id, pipeline, status).await?,
                    )
                } else {
                    let pipeline = pipeline.expect("pipeline build listing");
                    (
                        repo.list_page(project_id, pipeline, status, limit, offset)
                            .await?,
                        repo.count_by_project(project_id, pipeline, status).await?,
                    )
                }
            }
            Backend::Postgres { .. } => {
                let repo = self.postgres_store().await?.execution();
                let rows = if project_order {
                    repo.list_project_builds(project_id, pipeline, status, limit, offset)
                        .await?
                } else {
                    repo.list_builds(project_id, pipeline, status, limit, offset)
                        .await?
                };
                (rows, repo.count_builds(project_id, pipeline, status).await?)
            }
        };
        Ok(BuildPage { rows, total })
    }
    pub(crate) async fn build_detail(
        &self,
        project_id: i64,
        pipeline: &str,
        number: i64,
    ) -> Result<BuildDetail, Error> {
        let build = self.build(project_id, pipeline, number).await?;
        let jobs = match &self.backend {
            Backend::Sqlite { store, .. } => store.jobs().list_by_build(build.id).await?,
            Backend::Postgres { .. } => {
                self.postgres_store()
                    .await?
                    .execution()
                    .jobs_by_build(build.id)
                    .await?
            }
        };
        Ok(BuildDetail { build, jobs })
    }
    pub(crate) async fn stats(
        &self,
        project: &Project,
        pipeline: &str,
        requested_window: i64,
    ) -> Result<PipelineStats, Error> {
        self.definition(&project.name, pipeline).await?;
        let page = self
            .builds(
                project.id,
                Some(pipeline),
                None,
                requested_window.clamp(1, 100),
                0,
                false,
            )
            .await?;
        let window = requested_window.clamp(1, 100).min(page.total.max(0));
        let mut terminal_count = 0;
        let mut succeeded_count = 0;
        let mut durations = Vec::new();
        for row in page.rows.iter().take(window as usize) {
            if !row.status.is_terminal() {
                continue;
            }
            terminal_count += 1;
            if row.status == BuildStatus::Succeeded {
                succeeded_count += 1;
            }
            if let (Some(start), Some(end)) = (row.started_at, row.finished_at) {
                durations.push(end - start);
            }
        }
        let success_rate = (terminal_count > 0)
            .then(|| ((succeeded_count as f64 / terminal_count as f64) * 1000.0).round() / 10.0);
        let avg_duration_ms = if durations.is_empty() {
            None
        } else {
            let sum: i128 = durations.iter().map(|value| *value as i128).sum();
            Some((sum as f64 / durations.len() as f64).round() as i64)
        };
        Ok(PipelineStats {
            window,
            total_builds: page.total,
            terminal_count,
            succeeded_count,
            success_rate,
            avg_duration_ms,
            latest_build: page.rows.into_iter().next(),
        })
    }
    pub(crate) async fn trigger(&self, input: StartBuildInput) -> Result<BuildRow, Error> {
        Ok(match &self.backend {
            Backend::Sqlite { engine, .. } => engine.start_build(input).await?,
            Backend::Postgres { .. } => {
                self.postgres_engine(self.postgres_store().await?)
                    .start(
                        &input.project_name,
                        &input.pipeline_name,
                        input.trigger,
                        input.detail,
                    )
                    .await?
            }
        })
    }
    pub(crate) async fn cancel(
        &self,
        project_id: i64,
        pipeline: &str,
        number: i64,
    ) -> Result<BuildRow, Error> {
        let build = self.build(project_id, pipeline, number).await?;
        let row = match &self.backend {
            Backend::Sqlite { engine, .. } => engine.cancel_build(build.id).await?,
            Backend::Postgres { .. } => {
                self.postgres_engine(self.postgres_store().await?)
                    .cancel(build.id)
                    .await?
            }
        };
        row.ok_or_else(|| Error::NotFound(format!("构建 #{number} 不存在")))
    }
    pub(crate) async fn rerun(
        &self,
        project: &Project,
        pipeline: &str,
        number: i64,
        operator: &str,
        from_failed: bool,
    ) -> Result<BuildRow, Error> {
        let build = self.build(project.id, pipeline, number).await?;
        if !from_failed {
            let mut detail: TriggerDetail =
                serde_json::from_str(&build.trigger_detail).map_err(StoreError::DefinitionJson)?;
            detail.by = operator.to_owned();
            return self
                .trigger(StartBuildInput {
                    project_name: project.name.clone(),
                    pipeline_name: build.pipeline_name,
                    trigger: TriggerSource::Manual,
                    detail,
                })
                .await;
        }
        let conflict = || {
            Error::Conflict(format!(
                "构建 #{number} 当前状态不可从失败重跑（仅 failed/cancelled/timeout 终态可重跑）"
            ))
        };
        Ok(match &self.backend {
            Backend::Sqlite { store, engine } => {
                let rerun = store
                    .builds()
                    .rerun_from_failed(build.id)
                    .await?
                    .ok_or_else(conflict)?;
                engine.drive(rerun.id).await?;
                store
                    .builds()
                    .get(rerun.id)
                    .await?
                    .ok_or_else(|| Error::NotFound(format!("构建 #{number} 不存在")))?
            }
            Backend::Postgres { .. } => {
                let store = self.postgres_store().await?;
                let rerun = store
                    .execution()
                    .rerun_build_from_failed(build.id)
                    .await?
                    .ok_or_else(conflict)?;
                self.postgres_engine(store.clone()).drive(rerun.id).await?;
                store
                    .execution()
                    .build(rerun.id)
                    .await?
                    .ok_or_else(|| Error::NotFound(format!("构建 #{number} 不存在")))?
            }
        })
    }
    pub(crate) async fn triggers(
        &self,
        project_id: i64,
        pipeline: &str,
    ) -> Result<Vec<TriggerRow>, Error> {
        Ok(match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .triggers()
                    .list_by_pipeline(project_id, pipeline)
                    .await?
            }
            Backend::Postgres { .. } => {
                self.postgres_store()
                    .await?
                    .business_management()
                    .list_pipeline_triggers(project_id, pipeline)
                    .await?
            }
        })
    }
    pub(crate) async fn trigger_config(
        &self,
        project_id: i64,
        pipeline: &str,
        kind: TriggerKind,
    ) -> Result<TriggerRow, Error> {
        let row = match &self.backend {
            Backend::Sqlite { store, .. } => {
                store
                    .triggers()
                    .get_by_key(project_id, pipeline, kind)
                    .await?
            }
            Backend::Postgres { .. } => {
                self.postgres_store()
                    .await?
                    .business_management()
                    .get_trigger_by_key(project_id, pipeline, kind)
                    .await?
            }
        };
        row.ok_or_else(|| Error::NotFound(format!("触发器 {}/{} 不存在", pipeline, kind.as_str())))
    }
    pub(crate) async fn create_trigger(
        &self,
        project: &Project,
        pipeline: String,
        spec: TriggerSpecInput,
        enabled: bool,
    ) -> Result<TriggerRow, Error> {
        let kind = match &spec {
            TriggerSpecInput::Cron(_) => TriggerKind::Cron,
            TriggerSpecInput::Poll(_) => TriggerKind::Poll,
        };
        self.check_poll_project(project, kind)?;
        self.definition(&project.name, &pipeline)
            .await
            .map_err(|error| match error {
                Error::NotFound(_) => Error::NotFound(format!("pipeline {pipeline} 不存在")),
                other => other,
            })?;
        let spec = match spec {
            TriggerSpecInput::Cron(expr) => self.cron_spec(expr.ok_or(Error::MissingCronSpec)?)?,
            TriggerSpecInput::Poll(interval) => self.poll_spec(interval)?,
        };
        let input = TriggerInput {
            project_id: project.id,
            pipeline_name: pipeline,
            kind,
            spec,
            enabled,
        };
        Ok(match &self.backend {
            Backend::Sqlite { store, .. } => store.triggers().create(input).await?,
            Backend::Postgres { .. } => {
                self.postgres_store()
                    .await?
                    .business_management()
                    .create_trigger(input)
                    .await?
            }
        })
    }
    pub(crate) async fn update_trigger(
        &self,
        project: &Project,
        row: TriggerRow,
        spec: Option<&str>,
        enabled: Option<bool>,
    ) -> Result<TriggerRow, Error> {
        self.check_poll_project(project, row.kind)?;
        let reset = row.kind == TriggerKind::Poll && !row.enabled && enabled == Some(true);
        Ok(match &self.backend {
            Backend::Sqlite { store, .. } => {
                let repo = store.triggers();
                repo.update(row.id, spec, enabled).await?;
                if reset {
                    repo.reset_baseline(row.id).await?;
                }
                repo.get(row.id)
                    .await?
                    .ok_or_else(|| Error::NotFound("触发器不存在".into()))?
            }
            Backend::Postgres { .. } => {
                let repo = self.postgres_store().await?.business_management();
                repo.update_trigger(row.id, spec, enabled).await?;
                if reset {
                    repo.reset_trigger_baseline(row.id).await?;
                }
                repo.get_trigger(row.id)
                    .await?
                    .ok_or_else(|| Error::NotFound("触发器不存在".into()))?
            }
        })
    }
    fn check_poll_project(&self, project: &Project, kind: TriggerKind) -> Result<(), Error> {
        if kind == TriggerKind::Poll
            && project.scm_type == sisyphus_store::projects::repository::ScmType::None
        {
            Err(Error::NoScmPoll)
        } else {
            Ok(())
        }
    }
    pub(crate) fn cron_spec(&self, expr: String) -> Result<String, Error> {
        let spec = crate::trigger::CronSpec { expr };
        spec.validate().map_err(Error::TriggerSpec)?;
        Ok(spec.to_json())
    }
    pub(crate) fn poll_spec(&self, interval: Option<i64>) -> Result<String, Error> {
        let spec = crate::trigger::PollSpec {
            interval_minutes: interval.unwrap_or(self.poll_interval_minutes),
        };
        spec.validate().map_err(Error::TriggerSpec)?;
        Ok(spec.to_json())
    }
    pub(crate) async fn overview(&self, is_admin: bool, user_id: i64) -> Result<Overview, Error> {
        let (snapshot, recent) = match &self.backend {
            Backend::Sqlite { store, .. } => {
                let visible = store.projects().list_visible(is_admin, user_id).await?;
                (
                    store
                        .snapshot(store.agents().snapshot_stats().await?)
                        .await?,
                    store.recent_builds(&visible, RECENT_BUILDS_LIMIT).await?,
                )
            }
            Backend::Postgres { .. } => {
                let store = self.postgres_store().await?;
                let visible = store
                    .business_management()
                    .list_projects(is_admin, user_id, false)
                    .await?;
                (
                    store.snapshot().await?,
                    store.recent_builds(&visible, RECENT_BUILDS_LIMIT).await?,
                )
            }
        };
        crate::metrics::report_snapshot(&snapshot);
        Ok(Overview { snapshot, recent })
    }
}
