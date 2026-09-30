//! 项目管理员可观察的异步删除任务（票 #128）。

use crate::application::transfer::Application as TransferApplication;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Serialize;
use utoipa::ToSchema;

use super::{
    error::ApiError,
    policy::{RequireAdmin, RequireGlobalAdmin},
};
use crate::application::management::{
    Application as ManagementApplication, DeletionJob as ApplicationDeletionJob,
    DeletionScope as ApplicationDeletionScope, DeletionState as ApplicationDeletionState,
};
use sisyphus_store::artifacts::deletions::{DeletionJob, DeletionScope, DeletionState};

pub(crate) fn deletion_response(row: ApplicationDeletionJob) -> DeletionJob {
    DeletionJob {
        id: row.id,
        project_id: row.project_id,
        project_name: row.project_name,
        scope: match row.scope {
            ApplicationDeletionScope::Set => DeletionScope::Set,
            ApplicationDeletionScope::Build => DeletionScope::Build,
            ApplicationDeletionScope::Project => DeletionScope::Project,
        },
        state: match row.state {
            ApplicationDeletionState::Queued => DeletionState::Queued,
            ApplicationDeletionState::Running => DeletionState::Running,
            ApplicationDeletionState::Failed => DeletionState::Failed,
            ApplicationDeletionState::Completed => DeletionState::Completed,
        },
        pipeline_name: row.pipeline_name,
        build_number: row.build_number,
        set_id: row.set_id,
        attempts: row.attempts,
        last_error: row.last_error,
        created_at: row.created_at,
        updated_at: row.updated_at,
    }
}

#[derive(Debug, Serialize, ToSchema)]
/// 删除任务列表响应。
pub struct DeletionJobsResponse {
    /// 按创建时间倒序的删除任务。
    pub items: Vec<DeletionJob>,
}

/// 项目管理员查看本项目的产物删除队列。
#[utoipa::path(
    get,
    path = "/api/v1/projects/{name}/artifact-deletions",
    tag = "artifacts",
    responses(
        (status = 200, description = "项目删除任务与失败信息", body = DeletionJobsResponse),
        (status = 403, description = "需项目 admin 档", body = super::error::ErrorBody),
        (status = 404, description = "项目不存在或不可见", body = super::error::ErrorBody),
    )
)]
pub(crate) async fn list(
    State(state): State<TransferApplication>,
    RequireAdmin(access): RequireAdmin,
) -> Result<Json<DeletionJobsResponse>, ApiError> {
    Ok(Json(DeletionJobsResponse {
        items: state
            .object_app
            .list_deletions(access.project.id)
            .await?
            .into_iter()
            .collect(),
    }))
}

/// 将失败删除任务显式重新排队；重复请求保持当前状态。
#[utoipa::path(
    post,
    path = "/api/v1/projects/{name}/artifact-deletions/{id}/retry",
    tag = "artifacts",
    responses(
        (status = 202, description = "已重新排队", body = DeletionJob),
        (status = 403, description = "需项目 admin 档", body = super::error::ErrorBody),
        (status = 404, description = "任务不存在", body = super::error::ErrorBody),
    )
)]
pub(crate) async fn retry(
    State(state): State<TransferApplication>,
    RequireAdmin(access): RequireAdmin,
    Path((_project, id)): Path<(String, i64)>,
) -> Result<(StatusCode, Json<DeletionJob>), ApiError> {
    let job = state
        .object_app
        .retry_deletion(access.project.id, id)
        .await?
        .ok_or_else(|| ApiError::resource_not_found("删除任务不存在"))?;
    Ok((StatusCode::ACCEPTED, Json(job)))
}

/// 全局管理员查看项目删除队列；冻结项目不再能经项目授权面访问。
#[utoipa::path(
    get,
    path = "/api/v1/project-deletions",
    tag = "projects",
    responses(
        (status = 200, description = "项目删除任务", body = DeletionJobsResponse),
        (status = 403, description = "仅全局管理员可见", body = super::error::ErrorBody),
    )
)]
pub(crate) async fn list_projects(
    State(app): State<ManagementApplication>,
    RequireGlobalAdmin(_auth): RequireGlobalAdmin,
) -> Result<Json<DeletionJobsResponse>, ApiError> {
    Ok(Json(DeletionJobsResponse {
        items: app
            .list_project_deletions()
            .await
            .map_err(|error| super::map_management_error(error, "项目删除队列读取失败"))?
            .into_iter()
            .map(deletion_response)
            .collect(),
    }))
}

/// 全局管理员将失败的项目清理重新排队。
#[utoipa::path(
    post,
    path = "/api/v1/project-deletions/{id}/retry",
    tag = "projects",
    responses(
        (status = 202, description = "项目清理已重新排队", body = DeletionJob),
        (status = 403, description = "仅全局管理员可操作", body = super::error::ErrorBody),
        (status = 404, description = "项目删除任务不存在", body = super::error::ErrorBody),
    )
)]
pub(crate) async fn retry_project(
    State(app): State<ManagementApplication>,
    RequireGlobalAdmin(_auth): RequireGlobalAdmin,
    Path(id): Path<i64>,
) -> Result<(StatusCode, Json<DeletionJob>), ApiError> {
    let job = app
        .retry_project_deletion(id)
        .await
        .map_err(|error| super::map_management_error(error, "项目删除任务重试失败"))?;
    Ok((StatusCode::ACCEPTED, Json(deletion_response(job))))
}
