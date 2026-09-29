//! PostgreSQL artifact, log and cleanup REST surface.

use axum::{
    Router,
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use sisyphus_model::role::Permission;

use sisyphus_persistence::{
    PostgresPersistence,
    execution::{BuildDataBackend, builds::BuildRow, jobs::JobRow},
};

use super::{Runtime, authenticated, management_api::project_access};
use crate::{
    api::error::ApiError,
    auth::{TokenFamily, token_family, token_hash},
};

mod artifacts;
mod logs;
pub(super) mod maintenance;

pub(super) fn router() -> Router<Runtime> {
    Router::new()
        .merge(artifacts::router())
        .merge(logs::router())
        .merge(maintenance::router())
}

pub(super) async fn persistence(runtime: &Runtime) -> Result<PostgresPersistence, ApiError> {
    runtime
        .persistence
        .read()
        .await
        .clone()
        .ok_or_else(ApiError::unauthorized)
}

async fn build_data_backend(
    runtime: &Runtime,
    store: &PostgresPersistence,
    build_id: i64,
) -> Result<BuildDataBackend, ApiError> {
    let build = store
        .execution()
        .build(build_id)
        .await?
        .ok_or_else(|| ApiError::resource_not_found("构建不存在"))?;
    Ok(build
        .data_backend
        .unwrap_or(runtime.config.build_data_backend))
}

async fn agent_job(
    runtime: &Runtime,
    headers: &HeaderMap,
    job_id: i64,
) -> Result<(PostgresPersistence, JobRow), ApiError> {
    let token = crate::api::auth::bearer_token(headers).ok_or_else(ApiError::unauthorized)?;
    if token_family(&token) != Some(TokenFamily::Agent) {
        return Err(ApiError::unauthorized());
    }
    let store = persistence(runtime).await?;
    let execution = store.execution();
    let agent = store
        .agents()
        .agent_by_token(&token_hash(&token))
        .await?
        .ok_or_else(ApiError::unauthorized)?;
    let job = execution
        .job(job_id)
        .await?
        .filter(|row| row.agent_id == Some(agent.id))
        .ok_or_else(|| ApiError::resource_not_found("任务不存在"))?;
    let build = execution
        .build(job.build_id)
        .await?
        .ok_or_else(|| ApiError::resource_not_found("构建不存在"))?;
    let project = store
        .business_management()
        .get_project_by_id(build.project_id)
        .await?;
    if project.is_none() {
        return Err(ApiError::resource_not_found("任务不存在"));
    }
    Ok((store, job))
}

async fn build_access(
    runtime: &Runtime,
    headers: &HeaderMap,
    name: &str,
    pipeline: &str,
    number: i64,
    permission: Permission,
) -> Result<(PostgresPersistence, BuildRow), ApiError> {
    let (_, user) = authenticated(runtime, headers).await?;
    let store = persistence(runtime).await?;
    let project = project_access(&store.business_management(), &user, name, permission).await?;
    let build = store
        .execution()
        .build_by_number(project.id, pipeline, number)
        .await?
        .ok_or_else(|| ApiError::resource_not_found("构建不存在"))?;
    Ok((store, build))
}

async fn job_by_name(
    store: &PostgresPersistence,
    build: &BuildRow,
    name: &str,
    attempt: i32,
) -> Result<JobRow, ApiError> {
    store
        .execution()
        .jobs_by_build(build.id)
        .await?
        .into_iter()
        .find(|job| job.name == name && job.attempt == attempt)
        .ok_or_else(|| ApiError::resource_not_found("任务不存在"))
}

fn json_response(value: serde_json::Value) -> Response {
    axum::Json(value).into_response()
}
