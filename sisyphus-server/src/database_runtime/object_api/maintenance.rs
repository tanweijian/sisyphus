use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::json;
use sisyphus_model::role::Permission;
use sisyphus_persistence::postgres::BusinessManagement;
use sisyphus_storage::{
    object_store::{ObjectClass, ObjectPhase, artifact_blob_name, object_key},
    postgres::{PgStore, artifacts::ArtifactRepositoryFilter, deletions::DeletionScope},
};

use super::{Runtime, authenticated, build_access, json_response, store};
use crate::api::{
    artifact_repository::ArtifactRepositoryQuery, builds::DeleteBuildQuery,
    consistency::ConsistencyQuery, error::ApiError,
};

pub(super) fn router() -> Router<Runtime> {
    Router::new()
        .route("/projects/{name}/artifact-deletions", get(list_deletions))
        .route(
            "/projects/{name}/artifact-deletions/{id}/retry",
            post(retry_deletion),
        )
        .route("/artifact-repository", get(repository_status))
        .route("/artifact-repository/artifacts", get(repository_items))
        .route("/storage/consistency", get(consistency))
}

pub(in crate::database_runtime) async fn delete_build_data(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((project, pipeline, number)): Path<(String, String, i64)>,
    Query(query): Query<DeleteBuildQuery>,
) -> Result<Response, ApiError> {
    let (store, build) = build_access(
        &runtime,
        &headers,
        &project,
        &pipeline,
        number,
        Permission::Manage,
    )
    .await?;
    if !crate::api::csrf::cookie_write_allowed(&headers) {
        return Err(ApiError::csrf_rejected());
    }
    if !build.status.is_terminal() {
        return Err(ApiError::conflict("运行中或排队中构建不可删除"));
    }
    store
        .delete_build_data(
            &runtime.config.data_dir.join("artifacts"),
            build.id,
            runtime.s3.as_deref(),
        )
        .await?;
    if !query.delete_s3_artifacts {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let (_, user) = authenticated(&runtime, &headers).await?;
    let job = store
        .deletions()
        .enqueue_build(build.project_id, build.id, &user.username)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(job)).into_response())
}

async fn list_deletions(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<Response, ApiError> {
    let (_, user) = authenticated(&runtime, &headers).await?;
    let store = store(&runtime).await?;
    let project = super::project_access(
        &store.business_management(),
        &user,
        &name,
        Permission::Manage,
    )
    .await?;
    Ok(json_response(
        json!({"items":store.deletions().list_by_project(project.id).await?}),
    ))
}

async fn retry_deletion(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((name, id)): Path<(String, i64)>,
) -> Result<Response, ApiError> {
    let (_, user) = authenticated(&runtime, &headers).await?;
    let store = store(&runtime).await?;
    let project = super::project_access(
        &store.business_management(),
        &user,
        &name,
        Permission::Manage,
    )
    .await?;
    if !crate::api::csrf::cookie_write_allowed(&headers) {
        return Err(ApiError::csrf_rejected());
    }
    let job = store
        .deletions()
        .retry(project.id, id)
        .await?
        .ok_or_else(|| ApiError::resource_not_found("删除任务不存在"))?;
    Ok((StatusCode::ACCEPTED, Json(job)).into_response())
}

async fn consistency(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Query(query): Query<ConsistencyQuery>,
) -> Result<Response, ApiError> {
    let (_, user) = authenticated(&runtime, &headers).await?;
    if !user.is_admin {
        return Err(ApiError::forbidden("仅全局管理员可执行此操作"));
    }
    let store = store(&runtime).await?;
    let report = store
        .check_consistency(
            &runtime.config.data_dir.join("artifacts"),
            runtime.s3.as_deref(),
            query.deep_hash.unwrap_or(false),
        )
        .await?;
    Ok(Json(report).into_response())
}

async fn repository_status(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    authenticated(&runtime, &headers).await?;
    Ok(json_response(match &runtime.s3 {
        Some(s3) => {
            let view = s3.public_view();
            json!({"available":true,"reason":null,
            "backend":{"endpoint":view.endpoint,"region":view.region,"bucket":view.bucket,
                "prefix":view.prefix,"path_style":view.path_style}})
        }
        None => json!({"available":false,"reason":"s3_unconfigured","backend":null}),
    }))
}

async fn repository_items(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Query(query): Query<ArtifactRepositoryQuery>,
) -> Result<Response, ApiError> {
    let (_, user) = authenticated(&runtime, &headers).await?;
    if runtime.s3.is_none() {
        return Err(ApiError::conflict("制品库不可用：尚未配置 S3"));
    }
    let page = query.page.unwrap_or(1);
    let limit = query.limit.unwrap_or(50);
    if page < 1 || !(1..=100).contains(&limit) {
        return Err(ApiError::validation("制品库分页参数非法", vec![]));
    }
    let store = store(&runtime).await?;
    let ids = store
        .business_management()
        .list_projects(user.is_admin, user.id, false)
        .await?
        .into_iter()
        .map(|project| project.id)
        .collect::<Vec<_>>();
    let repo = store.artifacts(runtime.config.retention_days);
    let filter = ArtifactRepositoryFilter {
        project: query.project,
        pipeline: query.pipeline,
        build: query.build,
        job: query.job,
        attempt: query.attempt,
        name: query.name,
    };
    let rows = repo.list_repository_items(&ids, &filter).await?;
    let total = rows.len() as i64;
    let offset = ((page - 1) * limit) as usize;
    let items = rows.into_iter().skip(offset).take(limit as usize).map(|row| {
        let project = utf8_percent_encode(&row.project_name, NON_ALPHANUMERIC);
        let pipeline = utf8_percent_encode(&row.pipeline_name, NON_ALPHANUMERIC);
        let url = if row.kind == "set_entry" {
            row.artifact_name.as_ref().map(|_| format!("/api/v1/projects/{project}/pipelines/{pipeline}/builds/{}/artifact-sets/{}/file?path={}",
                row.build_number, row.item_id, utf8_percent_encode(&row.name, NON_ALPHANUMERIC)))
        } else { Some(format!("/api/v1/projects/{project}/pipelines/{pipeline}/builds/{}/artifacts/{}",
            row.build_number, utf8_percent_encode(&row.name, NON_ALPHANUMERIC))) };
        json!({"kind":row.kind,"id":row.item_id,"name":row.name,"set_name":row.set_name,"path":row.name,
            "size":row.size.max(0),"sha256":row.sha256,"executable":row.executable,"backend":row.backend,
            "availability":row.availability,"created_at":row.created_at,"source":{"project":row.project_name,
                "pipeline":row.pipeline_name,"build":row.build_number,"job":row.job_name,"attempt":row.attempt},
            "download_url":url})
    }).collect::<Vec<_>>();
    Ok(json_response(
        json!({"items":items,"total":total,"page":page,"limit":limit,
        "legacy_local_count":repo.count_local_artifacts(&ids).await?}),
    ))
}

/// Process one durable deletion job; object deletion is safe to repeat after restart.
pub(in crate::database_runtime) async fn run_deletion_once(
    runtime: &Runtime,
    store: &PgStore,
) -> Result<bool, sisyphus_storage::database::StoreError> {
    let repo = store.deletions();
    let Some(job) = repo
        .claim_next(sisyphus_storage::database::now_ms())
        .await?
    else {
        return Ok(false);
    };
    let result: Result<(), String> = async {
        let keys = repo.object_keys(&job).await.map_err(|e| e.to_string())?;
        let multipart = repo
            .multipart_uploads(&job)
            .await
            .map_err(|e| e.to_string())?;
        let pending = repo
            .pending_artifact_objects(&job)
            .await
            .map_err(|e| e.to_string())?;
        if job.scope == DeletionScope::Project {
            for id in repo
                .project_build_ids(job.project_id)
                .await
                .map_err(|e| e.to_string())?
            {
                store
                    .delete_build_data(
                        &runtime.config.data_dir.join("artifacts"),
                        id,
                        runtime.s3.as_deref(),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }
        if (!keys.is_empty() || !multipart.is_empty() || !pending.is_empty())
            && runtime.s3.is_none()
        {
            return Err("S3 后端未配置，无法删除对象".into());
        }
        if let Some(s3) = &runtime.s3 {
            for upload in multipart {
                if !upload.completed {
                    s3.abort_multipart_upload(&upload.object_key, &upload.upload_id)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                s3.delete_object(&upload.object_key)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            for artifact in pending {
                let blob = artifact_blob_name(
                    artifact.build_id,
                    artifact.job_id,
                    artifact.attempt,
                    &artifact.name,
                );
                let key = object_key(
                    s3.prefix(),
                    ObjectClass::Artifacts,
                    ObjectPhase::Temporary,
                    &blob,
                );
                s3.delete_object(&key).await.map_err(|e| e.to_string())?;
            }
            for key in keys {
                s3.delete_object(&key).await.map_err(|e| e.to_string())?;
            }
        }
        repo.complete(&job).await.map_err(|e| e.to_string())?;
        Ok(())
    }
    .await;
    if let Err(error) = result {
        repo.fail(job.id, &error).await?;
    }
    Ok(true)
}

pub(in crate::database_runtime) async fn run(runtime: Runtime) {
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(30));
    loop {
        ticker.tick().await;
        let Ok(store) = store(&runtime).await else {
            continue;
        };
        if crate::database_runtime::auth_store(&store)
            .setup_needed()
            .await
            .unwrap_or(true)
        {
            continue;
        }
        if let Err(error) = cleanup_multipart(&runtime, &store).await {
            tracing::warn!(%error, "PostgreSQL 过期分片上传清理失败");
        }
        loop {
            match run_deletion_once(&runtime, &store).await {
                Ok(true) => continue,
                Ok(false) => break,
                Err(error) => {
                    tracing::warn!(%error, "PostgreSQL 删除扫描失败");
                    break;
                }
            }
        }
    }
}

async fn cleanup_multipart(
    runtime: &Runtime,
    store: &PgStore,
) -> Result<(), sisyphus_storage::database::StoreError> {
    let Some(s3) = &runtime.s3 else { return Ok(()) };
    let repo = store.artifacts(runtime.config.retention_days);
    let now = sisyphus_storage::database::now_ms();
    for row in repo.list_expired_multipart(now).await? {
        let Ok(_guard) = repo.lock_build_writes(row.build_id).await else {
            continue;
        };
        let Some(current) = repo
            .find_multipart(row.build_id, row.job_id, row.attempt, &row.name)
            .await?
        else {
            continue;
        };
        if current.upload_id != row.upload_id || current.expires_at > now {
            continue;
        }
        if !current.completed
            && let Err(error) = s3
                .abort_multipart_upload(&current.object_key, &current.upload_id)
                .await
        {
            tracing::warn!(%error, "过期分片会话中止失败，保留登记待重试");
            continue;
        }
        if let Err(error) = s3.delete_object(&current.object_key).await {
            tracing::warn!(%error, "过期分片对象删除失败，保留登记待重试");
            continue;
        }
        repo.cleanup_expired_multipart(&current).await?;
    }
    Ok(())
}
