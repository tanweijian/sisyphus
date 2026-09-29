use super::write_allowed;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use sisyphus_model::role::Permission;
use sisyphus_persistence::postgres::ExecutionStore;
use sisyphus_persistence::{
    PostgresPersistence,
    execution::builds::{BuildRow, TriggerSource},
};

use super::super::{
    Runtime,
    management_api::{context, project_access},
    postgres_engine::PgEngine,
};
use crate::api::builds as dto;
use crate::api::builds::BuildAcceptedResponse;
use crate::api::builds::BuildDetailResponse;
use crate::api::builds::BuildListResponse;
use crate::api::builds::ListBuildsQuery;
use crate::api::builds::ProjectBuildsQuery;
use crate::api::builds::RerunBuildRequest;
use crate::api::builds::RerunModeDto;
use crate::api::builds::TriggerBuildRequest;
use crate::api::error::ApiError;
use crate::api::error::parse_body;
use crate::engine::ParameterOverride;
use crate::engine::TriggerDetail;
use sisyphus_persistence::database::now_ms;

pub(super) fn router() -> Router<Runtime> {
    Router::new()
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds",
            get(list).post(trigger),
        )
        .route("/projects/{name}/builds", get(list_project))
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}",
            get(detail).delete(super::super::object_api::maintenance::delete_build_data),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/cancel",
            post(cancel),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/rerun",
            post(rerun),
        )
}

fn engine(runtime: &Runtime, store: PostgresPersistence) -> PgEngine {
    PgEngine::new(
        store,
        runtime.config.master_key_path.clone(),
        runtime.config.build_data_backend,
    )
}

async fn access(
    runtime: &Runtime,
    headers: &HeaderMap,
    name: &str,
    permission: Permission,
) -> Result<
    (
        sisyphus_persistence::projects::repository::Project,
        PostgresPersistence,
        ExecutionStore,
    ),
    ApiError,
> {
    let (user, management) = context(runtime, headers).await?;
    let project = project_access(&management, &user, name, permission).await?;
    let store = runtime
        .persistence
        .read()
        .await
        .clone()
        .ok_or_else(ApiError::unauthorized)?;
    let execution = store.execution();
    Ok((project, store, execution))
}

async fn load(
    execution: &ExecutionStore,
    project_id: i64,
    pipeline: &str,
    number: i64,
) -> Result<BuildRow, ApiError> {
    execution
        .build_by_number(project_id, pipeline, number)
        .await?
        .ok_or_else(|| ApiError::resource_not_found(format!("构建 #{number} 不存在")))
}

async fn trigger(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((name, pipeline)): Path<(String, String)>,
    body: Bytes,
) -> Result<(StatusCode, Json<BuildAcceptedResponse>), ApiError> {
    let (_, store, _) = access(&runtime, &headers, &name, Permission::Run).await?;
    write_allowed(&headers)?;
    let req: TriggerBuildRequest = if body.is_empty() {
        TriggerBuildRequest::default()
    } else {
        parse_body(&body)?
    };
    let (user, _) = context(&runtime, &headers).await?;
    let detail = TriggerDetail {
        by: user.username,
        branch: req.branch,
        commit: req.commit,
        revision: req.revision,
        params: req
            .params
            .into_iter()
            .map(|(name, value)| ParameterOverride { name, value })
            .collect(),
    };
    let row = engine(&runtime, store)
        .start(&name, &pipeline, TriggerSource::Manual, detail)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(dto::build_accepted(&row))))
}

async fn list(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((name, pipeline)): Path<(String, String)>,
    Query(query): Query<ListBuildsQuery>,
) -> Result<Json<BuildListResponse>, ApiError> {
    let (project, _, execution) = access(&runtime, &headers, &name, Permission::View).await?;
    let (limit, page) = dto::parse_paging(&query)?;
    let status = dto::parse_status_filter(&query)?;
    let offset = (page - 1) * limit;
    let rows = execution
        .list_builds(project.id, Some(&pipeline), status, limit, offset)
        .await?;
    let total = execution
        .count_builds(project.id, Some(&pipeline), status)
        .await?;
    Ok(Json(BuildListResponse {
        items: rows.iter().map(dto::build_summary).collect(),
        total,
        page,
        limit,
    }))
}

async fn list_project(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Query(query): Query<ProjectBuildsQuery>,
) -> Result<Json<BuildListResponse>, ApiError> {
    let (project, _, execution) = access(&runtime, &headers, &name, Permission::View).await?;
    let (limit, page) = dto::parse_project_paging(&query)?;
    let status = dto::parse_project_status_filter(&query)?;
    let pipeline = query
        .pipeline
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let offset = (page - 1)
        .checked_mul(limit)
        .ok_or_else(|| ApiError::validation("构建分页参数非法", vec![]))?;
    let rows = execution
        .list_builds(project.id, pipeline, status, limit, offset)
        .await?;
    let total = execution.count_builds(project.id, pipeline, status).await?;
    Ok(Json(BuildListResponse {
        items: rows.iter().map(dto::build_summary).collect(),
        total,
        page,
        limit,
    }))
}

async fn detail(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((name, pipeline, number)): Path<(String, String, i64)>,
) -> Result<Json<BuildDetailResponse>, ApiError> {
    let (project, _, execution) = access(&runtime, &headers, &name, Permission::View).await?;
    let row = load(&execution, project.id, &pipeline, number).await?;
    let jobs = execution.jobs_by_build(row.id).await?;
    Ok(Json(BuildDetailResponse {
        number: row.number,
        pipeline_name: row.pipeline_name.clone(),
        status: row.status.into(),
        trigger: row.trigger.into(),
        trigger_by: dto::trigger_by(&row),
        attempt: row.attempt,
        started_at: row.started_at,
        finished_at: row.finished_at,
        cancelled_at: row.cancelled_at,
        elapsed_ms: dto::elapsed(&row, now_ms()),
        stages: dto::stage_views(&row, &jobs),
    }))
}

async fn cancel(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((name, pipeline, number)): Path<(String, String, i64)>,
) -> Result<(StatusCode, Json<BuildAcceptedResponse>), ApiError> {
    let (project, store, execution) = access(&runtime, &headers, &name, Permission::Run).await?;
    write_allowed(&headers)?;
    let row = load(&execution, project.id, &pipeline, number).await?;
    let cancelled = engine(&runtime, store)
        .cancel(row.id)
        .await?
        .ok_or_else(|| ApiError::resource_not_found(format!("构建 #{number} 不存在")))?;
    Ok((StatusCode::ACCEPTED, Json(dto::build_accepted(&cancelled))))
}

async fn rerun(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((name, pipeline, number)): Path<(String, String, i64)>,
    body: Bytes,
) -> Result<(StatusCode, Json<BuildAcceptedResponse>), ApiError> {
    let (project, store, execution) = access(&runtime, &headers, &name, Permission::Run).await?;
    write_allowed(&headers)?;
    let req: RerunBuildRequest = parse_body(&body)?;
    let row = load(&execution, project.id, &pipeline, number).await?;
    let new_row = match req.mode {
        RerunModeDto::FromScratch => {
            let mut detail: TriggerDetail = serde_json::from_str(&row.trigger_detail)
                .map_err(|error| ApiError::internal("trigger detail", &error))?;
            let (user, _) = context(&runtime, &headers).await?;
            detail.by = user.username;
            engine(&runtime, store)
                .start(&name, &pipeline, TriggerSource::Manual, detail)
                .await?
        }
        RerunModeDto::FromFailed => execution
            .rerun_build_from_failed(row.id)
            .await?
            .ok_or_else(|| ApiError::conflict(format!("构建 #{number} 当前状态不可从失败重跑")))?,
    };
    Ok((StatusCode::ACCEPTED, Json(dto::build_accepted(&new_row))))
}
