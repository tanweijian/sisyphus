use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures::StreamExt;
use serde_json::{Value, json};
use sisyphus_model::{role::Permission, validate::BuildSnapshot};
use sisyphus_persistence::{
    PostgresPersistence,
    artifacts::{
        ArtifactBackend, ArtifactMeta, ArtifactMetaRepo, ArtifactState, ArtifactStore,
        LocalDiskArtifactStore, validate_artifact_name,
    },
    execution::jobs::JobRow,
    object_store::ObjectStore,
};

use super::{Runtime, agent_job, build_access, build_data_backend, json_response};
use crate::api::{
    artifacts::{
        ArtifactCompleteRequest, ArtifactSetRequest, ArtifactUploadGrantRequest,
        ArtifactUploadUrlResponse, ArtifactUploadedResponse, SetFileQuery,
    },
    error::{ApiError, parse_body},
};

const PRESIGN_SECS: i64 = 300;

pub(super) fn router() -> Router<Runtime> {
    Router::new()
        .route("/agent/artifacts/{job_id}/preflight", post(preflight))
        .route("/agent/artifacts/{job_id}/sets", post(create_set))
        .route(
            "/agent/artifacts/{job_id}/sets/{set_id}/publish",
            post(publish_set),
        )
        .route(
            "/agent/artifacts/{job_id}/sets/{set_id}/file",
            get(agent_set_file),
        )
        .route("/agent/artifacts/{job_id}/{name}", post(upload))
        .route(
            "/agent/artifacts/{job_id}/{name}/upload-url",
            post(upload_url),
        )
        .route("/agent/artifacts/{job_id}/{name}/complete", post(complete))
        .route(
            "/agent/artifacts/{job_id}/downloads/{source_job}/{name}",
            get(agent_download),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/artifacts",
            get(list),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/artifact-sets",
            get(list_sets),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/artifact-sets/{set_id}",
            axum::routing::delete(delete_set),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/artifact-sets/{set_id}/file",
            get(download_set_file),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/builds/{number}/artifacts/{artifact}",
            get(download),
        )
}

fn set_entries(
    runtime: &Runtime,
    request: &ArtifactSetRequest,
) -> Result<Vec<ArtifactSetEntry>, ApiError> {
    let mut paths = std::collections::HashSet::new();
    let mut total = 0_u64;
    let mut files = 0;
    let mut entries = Vec::new();
    for entry in &request.entries {
        let valid = crate::api::artifacts::valid_set_path(&entry.path);
        if !valid || !paths.insert(entry.path.to_lowercase()) {
            return Err(ApiError::validation("产物集路径非法或跨平台冲突", vec![]));
        }
        let kind = match entry.kind {
            sisyphus_persistence::artifacts::repository::ArtifactEntryKind::File => {
                ArtifactEntryKind::File
            }
            sisyphus_persistence::artifacts::repository::ArtifactEntryKind::Directory => {
                ArtifactEntryKind::Directory
            }
        };
        if kind == ArtifactEntryKind::File {
            files += 1;
            total = total.saturating_add(entry.size);
            if entry.size > runtime.config.artifact_transfer_limits.single_file_limit
                || entry.size > i64::MAX as u64
                || entry.sha256.len() != 64
                || !entry.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(ApiError::validation("产物集文件大小或摘要非法", vec![]));
            }
        } else if entry.size != 0 || !entry.sha256.is_empty() || entry.executable {
            return Err(ApiError::validation("产物集目录条目非法", vec![]));
        }
        entries.push(ArtifactSetEntry {
            path: entry.path.clone(),
            kind,
            size: entry.size as i64,
            sha256: entry.sha256.to_ascii_lowercase(),
            executable: entry.executable,
            artifact_name: None,
        });
    }
    if files > 10_000 || total > runtime.config.artifact_transfer_limits.task_limit {
        return Err(ApiError::validation("产物集超出限额", vec![]));
    }
    for entry in &entries {
        let mut parent = entry.path.as_str();
        while let Some((prefix, _)) = parent.rsplit_once('/') {
            if entries.iter().any(|other| {
                other.kind == ArtifactEntryKind::File && other.path.eq_ignore_ascii_case(prefix)
            }) {
                return Err(ApiError::validation("文件不能作为目录父级", vec![]));
            }
            parent = prefix;
        }
    }
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(entries)
}

async fn set_response(
    runtime: &Runtime,
    repo: &ArtifactMetadataRepo,
    set: ArtifactSetRow,
) -> Result<Value, ApiError> {
    let mut items = Vec::new();
    let mut availability = "ready";
    for entry in repo.set_entries(set.id).await? {
        let state = if let Some(name) = entry.artifact_name.as_deref() {
            match repo
                .find_for_job(set.build_id, set.job_id, set.attempt, name)
                .await?
            {
                None => "missing",
                Some(meta) if meta.state != ArtifactState::Ready => "missing",
                Some(meta) if meta.backend == ArtifactBackend::S3 => match &runtime.s3 {
                    None => "unavailable",
                    Some(s3) => match ObjectStore::head(s3.as_ref(), &meta.path).await {
                        Ok(info) if info.size == meta.size => "ready",
                        Ok(_) => "missing",
                        Err(_) => "unavailable",
                    },
                },
                Some(meta) if disk(runtime).inspect_state(&meta).await? == ArtifactState::Ready => {
                    "ready"
                }
                Some(_) => "missing",
            }
        } else {
            "ready"
        };
        if state == "unavailable" {
            availability = "unavailable"
        } else if state == "missing" && availability == "ready" {
            availability = "missing"
        }
        items.push(json!({"entry":entry,"state":state}));
    }
    Ok(json!({"set":set,"entries":items,"availability":availability}))
}

async fn create_set(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(job_id): Path<i64>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (store, job) = agent_job(&runtime, &headers, job_id).await?;
    let persistence = super::persistence(&runtime).await?;
    let request: ArtifactSetRequest = parse_body(&body)?;
    validate_artifact_name(&request.name)
        .map_err(|e| ApiError::validation(e.to_string(), vec![]))?;
    if request.name.starts_with(".set-") {
        return Err(ApiError::conflict("内部文件名不能声明为产物集"));
    }
    let repo = metadata(&runtime, &persistence);
    declared_upload(&store, &repo, &job, &request.name).await?;
    let _guard = repo.lock_build_writes(job.build_id).await?;
    if repo
        .find_including_pending_for_job(job.build_id, job.id, job.attempt, &request.name)
        .await?
        .is_some()
    {
        return Err(ApiError::conflict("同名产物已经作为普通文件上传"));
    }
    let entries = set_entries(&runtime, &request)?;
    let (set, _) = repo
        .create_set(job.build_id, job.id, job.attempt, &request.name, &entries)
        .await
        .map_err(|e| ApiError::conflict(e.to_string()))?;
    Ok(json_response(set_response(&runtime, &repo, set).await?))
}

async fn publish_set(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((job_id, set_id)): Path<(i64, i64)>,
) -> Result<StatusCode, ApiError> {
    let (_store, job) = agent_job(&runtime, &headers, job_id).await?;
    let persistence = super::persistence(&runtime).await?;
    let repo = metadata(&runtime, &persistence);
    let _guard = repo.lock_build_writes(job.build_id).await?;
    let set = repo
        .set(set_id)
        .await?
        .filter(|set| set.job_id == job.id && set.attempt == job.attempt)
        .ok_or_else(|| ApiError::resource_not_found("产物集不存在"))?;
    if set.state == ArtifactSetState::Ready {
        return Ok(StatusCode::OK);
    }
    repo.publish_set(set_id)
        .await
        .map_err(|e| ApiError::conflict(e.to_string()))?;
    Ok(StatusCode::CREATED)
}

async fn list_sets(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((project, pipeline, number)): Path<(String, String, i64)>,
) -> Result<Response, ApiError> {
    let (_store, build) = build_access(
        &runtime,
        &headers,
        &project,
        &pipeline,
        number,
        Permission::View,
    )
    .await?;
    let persistence = super::persistence(&runtime).await?;
    let repo = metadata(&runtime, &persistence);
    let mut items = Vec::new();
    for set in repo.list_sets(build.id).await? {
        items.push(set_response(&runtime, &repo, set).await?);
    }
    Ok(json_response(json!({"items":items})))
}

async fn set_file(
    runtime: &Runtime,
    repo: &ArtifactMetadataRepo,
    set: ArtifactSetRow,
    path: &str,
) -> Result<Response, ApiError> {
    let entry = repo
        .set_entries(set.id)
        .await?
        .into_iter()
        .find(|entry| entry.path == path && entry.kind == ArtifactEntryKind::File)
        .ok_or_else(|| ApiError::resource_not_found("产物文件不存在"))?;
    let name = entry
        .artifact_name
        .ok_or_else(|| ApiError::resource_not_found("产物文件不存在"))?;
    let meta = repo
        .find_for_job(set.build_id, set.job_id, set.attempt, &name)
        .await?
        .ok_or_else(|| ApiError::conflict("产物正文尚未就绪"))?;
    artifact_response(runtime, repo, meta).await
}

async fn download_set_file(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((project, pipeline, number, set_id)): Path<(String, String, i64, i64)>,
    Query(query): Query<SetFileQuery>,
) -> Result<Response, ApiError> {
    let (_store, build) = build_access(
        &runtime,
        &headers,
        &project,
        &pipeline,
        number,
        Permission::View,
    )
    .await?;
    let persistence = super::persistence(&runtime).await?;
    let repo = metadata(&runtime, &persistence);
    let set = repo
        .set(set_id)
        .await?
        .filter(|set| set.build_id == build.id && set.state == ArtifactSetState::Ready)
        .ok_or_else(|| ApiError::resource_not_found("产物集不存在"))?;
    set_file(&runtime, &repo, set, &query.path).await
}

async fn agent_set_file(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((job_id, set_id)): Path<(i64, i64)>,
    Query(query): Query<SetFileQuery>,
) -> Result<Response, ApiError> {
    let (store, job) = agent_job(&runtime, &headers, job_id).await?;
    let persistence = super::persistence(&runtime).await?;
    let repo = metadata(&runtime, &persistence);
    let set = repo
        .set(set_id)
        .await?
        .filter(|set| set.build_id == job.build_id && set.state == ArtifactSetState::Ready)
        .ok_or_else(|| ApiError::resource_not_found("产物集不存在"))?;
    let source = store
        .execution()
        .job(set.job_id)
        .await?
        .ok_or_else(|| ApiError::resource_not_found("来源任务不存在"))?;
    if !declared_download(&store, &job, &source.name, &set.name).await? {
        return Err(ApiError::resource_not_found("依赖产物不在下载声明内"));
    }
    set_file(&runtime, &repo, set, &query.path).await
}

async fn delete_set(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((project, pipeline, number, set_id)): Path<(String, String, i64, i64)>,
) -> Result<Response, ApiError> {
    let (_store, build) = build_access(
        &runtime,
        &headers,
        &project,
        &pipeline,
        number,
        Permission::Manage,
    )
    .await?;
    if !build.status.is_terminal() {
        return Err(ApiError::conflict("构建运行中，不可删除产物集"));
    }
    if !crate::api::csrf::cookie_write_allowed(&headers) {
        return Err(ApiError::csrf_rejected());
    }
    let (_, user) = super::authenticated(&runtime, &headers).await?;
    let persistence = super::persistence(&runtime).await?;
    let job = persistence
        .deletions()
        .enqueue_set(build.project_id, build.id, set_id, &user.username)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(job)).into_response())
}

fn disk(runtime: &Runtime) -> LocalDiskArtifactStore {
    LocalDiskArtifactStore::new(runtime.config.data_dir.join("artifacts"))
}

fn metadata(runtime: &Runtime, persistence: &PostgresPersistence) -> ArtifactMetadataRepo {
    persistence.artifacts(runtime.config.retention_days)
}

fn declared_uploads(job: &JobRow) -> Vec<String> {
    job.spec_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|spec| {
            spec.get("artifact_uploads")
                .and_then(Value::as_array)
                .cloned()
        })
        .unwrap_or_default()
        .iter()
        .filter_map(|item| {
            item.get("name")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .collect()
}

async fn declared_upload(
    store: &PostgresPersistence,
    repo: &ArtifactMetadataRepo,
    job: &JobRow,
    name: &str,
) -> Result<(), ApiError> {
    if name.starts_with(".set-") {
        if repo
            .pending_set_file(job.build_id, job.id, job.attempt, name)
            .await?
            .is_some()
        {
            return Ok(());
        }
        return Err(ApiError::resource_not_found("产物集文件不存在"));
    }
    if declared_uploads(job).contains(&name.to_owned()) {
        return Ok(());
    }
    let build = store
        .execution()
        .build(job.build_id)
        .await?
        .ok_or_else(|| ApiError::resource_not_found("构建不存在"))?;
    let snapshot: BuildSnapshot = serde_json::from_str(&build.snapshot)
        .map_err(|e| ApiError::internal("解析构建快照", &e))?;
    let found = snapshot
        .pipeline
        .stages
        .get(job.stage_index as usize)
        .and_then(|stage| {
            stage
                .jobs
                .iter()
                .find(|candidate| candidate.name == job.name)
        })
        .is_some_and(|job| {
            job.artifact_uploads
                .iter()
                .any(|upload| upload.name == name)
        });
    if found {
        Ok(())
    } else {
        Err(ApiError::validation("产物名不在本任务上传声明内", vec![]))
    }
}

async fn declared_download(
    store: &PostgresPersistence,
    job: &JobRow,
    source: &str,
    name: &str,
) -> Result<bool, ApiError> {
    let from_spec = job
        .spec_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|spec| {
            spec.get("artifact_downloads")
                .and_then(Value::as_array)
                .cloned()
        })
        .unwrap_or_default()
        .iter()
        .any(|item| {
            item.get("job").and_then(Value::as_str) == Some(source)
                && item.get("name").and_then(Value::as_str) == Some(name)
        });
    if from_spec {
        return Ok(true);
    }
    let build = store
        .execution()
        .build(job.build_id)
        .await?
        .ok_or_else(|| ApiError::resource_not_found("构建不存在"))?;
    let snapshot: BuildSnapshot = serde_json::from_str(&build.snapshot)
        .map_err(|e| ApiError::internal("解析构建快照", &e))?;
    Ok(snapshot
        .pipeline
        .stages
        .get(job.stage_index as usize)
        .and_then(|stage| {
            stage
                .jobs
                .iter()
                .find(|candidate| candidate.name == job.name)
        })
        .is_some_and(|candidate| {
            candidate
                .artifact_downloads
                .iter()
                .any(|download| download.job == source && download.name == name)
        }))
}

async fn own(
    runtime: &Runtime,
    headers: &HeaderMap,
    job_id: i64,
    name: &str,
) -> Result<(PostgresPersistence, JobRow, ArtifactMetadataRepo), ApiError> {
    validate_artifact_name(name).map_err(|e| ApiError::validation(e.to_string(), vec![]))?;
    let (store, job) = agent_job(runtime, headers, job_id).await?;
    let persistence = super::persistence(runtime).await?;
    let repo = metadata(runtime, &persistence);
    declared_upload(&store, &repo, &job, name).await?;
    if !name.starts_with(".set-") && repo.set_by_name(job.id, job.attempt, name).await?.is_some() {
        return Err(ApiError::conflict("同名产物已经作为目录清单创建"));
    }
    Ok((store, job, repo))
}

async fn enforce_transfer_limits(
    runtime: &Runtime,
    repo: &ArtifactMetadataRepo,
    job: &JobRow,
    name: &str,
    size: u64,
) -> Result<(), ApiError> {
    let limits = runtime.config.artifact_transfer_limits;
    if size > limits.single_file_limit {
        return Err(ApiError::validation("产物超过单文件限额", vec![]));
    }
    if repo
        .other_upload_bytes(job.id, job.attempt, name)
        .await?
        .saturating_add(size)
        > limits.task_limit
    {
        return Err(ApiError::validation("产物超过单任务限额", vec![]));
    }
    Ok(())
}

async fn preflight(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(job_id): Path<i64>,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let (store, job) = agent_job(&runtime, &headers, job_id).await?;
    let request: crate::api::artifacts::ArtifactPreflightRequest = parse_body(&body)?;
    let persistence = super::persistence(&runtime).await?;
    let repo = metadata(&runtime, &persistence);
    let mut names = std::collections::HashSet::new();
    let mut total = 0_u64;
    for file in request.files {
        validate_artifact_name(&file.name)
            .map_err(|e| ApiError::validation(e.to_string(), vec![]))?;
        declared_upload(&store, &repo, &job, &file.name).await?;
        if !names.insert(file.name)
            || file.size > runtime.config.artifact_transfer_limits.single_file_limit
        {
            return Err(ApiError::validation("产物上传清单重复或超限", vec![]));
        }
        total = total.saturating_add(file.size);
    }
    if total > runtime.config.artifact_transfer_limits.task_limit {
        return Err(ApiError::validation("产物超过单任务限额", vec![]));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn upload(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((job_id, name)): Path<(i64, String)>,
    body: Body,
) -> Result<(StatusCode, Json<ArtifactUploadedResponse>), ApiError> {
    let (_store, job, repo) = own(&runtime, &headers, job_id, &name).await?;
    if build_data_backend(&runtime, &_store, job.build_id).await?
        == sisyphus_persistence::execution::BuildDataBackend::S3
    {
        return Err(ApiError::conflict("本构建使用 S3：请经预签名 URL 直传"));
    }
    // Retention holds the same build row lock while removing local bytes.
    let guard = repo.lock_build_writes(job.build_id).await?;
    let expected = if name.starts_with(".set-") {
        repo.pending_set_file(job.build_id, job.id, job.attempt, &name)
            .await?
    } else {
        None
    };
    if let Some(entry) = &expected {
        if repo
            .find_for_job(job.build_id, job.id, job.attempt, &name)
            .await?
            .is_some()
        {
            return Err(ApiError::conflict("已校验的集合文件不能覆盖"));
        }
        enforce_transfer_limits(&runtime, &repo, &job, &name, entry.size as u64).await?;
    }
    let stream = body
        .into_data_stream()
        .map(|result| {
            result
                .map(|bytes| bytes.to_vec())
                .map_err(std::io::Error::other)
        })
        .boxed();
    let local = disk(&runtime);
    let meta = ArtifactPublication::new(&repo)
        .upload_local(
            &local,
            &upload_target(&job, &name),
            stream,
            expected
                .as_ref()
                .map(|e| (e.size as u64, e.sha256.as_str())),
        )
        .await?;
    drop(guard);
    Ok((
        StatusCode::CREATED,
        Json(ArtifactUploadedResponse {
            name: meta.name,
            size: meta.size,
            sha256: meta.sha256,
        }),
    ))
}

async fn upload_url(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((job_id, name)): Path<(i64, String)>,
    body: Bytes,
) -> Result<Json<ArtifactUploadUrlResponse>, ApiError> {
    let (_store, job, repo) = own(&runtime, &headers, job_id, &name).await?;
    if build_data_backend(&runtime, &_store, job.build_id).await?
        != sisyphus_persistence::execution::BuildDataBackend::S3
    {
        return Err(ApiError::conflict("本构建使用本地存储"));
    }
    let _guard = repo.lock_build_writes(job.build_id).await?;
    let s3 = runtime
        .s3
        .as_ref()
        .ok_or_else(|| ApiError::conflict("未配置 S3"))?;
    let request: ArtifactUploadGrantRequest = parse_body(&body)?;
    enforce_transfer_limits(&runtime, &repo, &job, &name, request.size).await?;
    if let Some(entry) = repo
        .pending_set_file(job.build_id, job.id, job.attempt, &name)
        .await?
        && request.size != entry.size as u64
    {
        return Err(ApiError::conflict("文件大小与清单不一致"));
    }
    let grant = ArtifactPublication::new(&repo)
        .grant(
            s3.as_ref(),
            s3.prefix(),
            &upload_target(&job, &name),
            request.size,
            runtime.config.artifact_transfer_limits.into(),
            PRESIGN_SECS,
        )
        .await?;
    Ok(Json(upload_grant_response(grant)))
}
async fn complete(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((job_id, name)): Path<(i64, String)>,
    body: Bytes,
) -> Result<(StatusCode, Json<ArtifactUploadedResponse>), ApiError> {
    validate_artifact_name(&name).map_err(|e| ApiError::validation(e.to_string(), vec![]))?;
    let (store, job) = agent_job(&runtime, &headers, job_id).await?;
    if build_data_backend(&runtime, &store, job.build_id).await?
        != sisyphus_persistence::execution::BuildDataBackend::S3
    {
        return Err(ApiError::conflict("本构建使用本地存储"));
    }
    let persistence = super::persistence(&runtime).await?;
    let repo = metadata(&runtime, &persistence);
    let _guard = repo.lock_build_writes(job.build_id).await?;
    let s3 = runtime
        .s3
        .as_ref()
        .ok_or_else(|| ApiError::conflict("未配置 S3"))?;
    let request: ArtifactCompleteRequest = parse_body(&body)?;
    enforce_transfer_limits(&runtime, &repo, &job, &name, request.size).await?;
    let digest = request.sha256.to_ascii_lowercase();
    let ready = repo
        .find_including_pending_for_job(job.build_id, job.id, job.attempt, &name)
        .await?
        .is_some_and(|meta| {
            meta.state == ArtifactState::Ready && meta.backend == ArtifactBackend::S3
        });
    if !ready {
        declared_upload(&store, &repo, &job, &name).await?;
        if let Some(entry) = repo
            .pending_set_file(job.build_id, job.id, job.attempt, &name)
            .await?
            && (entry.size as u64 != request.size || entry.sha256 != digest)
        {
            return Err(ApiError::conflict("文件大小或摘要与清单不一致"));
        }
    }
    let parts = request
        .parts
        .iter()
        .map(|part| (part.part_number, part.etag.clone()))
        .collect::<Vec<_>>();
    let (meta, published) = ArtifactPublication::new(&repo)
        .complete(
            s3.as_ref(),
            s3.prefix(),
            &upload_target(&job, &name),
            CompleteUpload {
                size: request.size,
                sha256: &digest,
                upload_id: request.upload_id.as_deref(),
                parts: &parts,
            },
            runtime.config.artifact_transfer_limits.into(),
        )
        .await?;
    Ok((
        if published {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        Json(ArtifactUploadedResponse {
            name: meta.name,
            size: meta.size,
            sha256: meta.sha256,
        }),
    ))
}
async fn artifact_response(
    runtime: &Runtime,
    repo: &ArtifactMetadataRepo,
    meta: ArtifactMeta,
) -> Result<Response, ApiError> {
    if meta.state != ArtifactState::Ready {
        return Err(ApiError::conflict("产物正文不可用"));
    }
    let stream = match sisyphus_persistence::artifacts::publication::download(
        &disk(runtime),
        runtime.s3.as_deref(),
        &meta,
        PRESIGN_SECS,
    )
    .await
    {
        Ok(ArtifactDownload::Redirect(url)) => {
            return Ok((StatusCode::FOUND, [(header::LOCATION, url)]).into_response());
        }
        Ok(ArtifactDownload::Local(stream)) => stream,
        Err(error) => {
            if meta.backend == ArtifactBackend::Local
                && let (Some(job_id), Some(attempt)) = (meta.job_id, meta.attempt)
            {
                let _ = repo
                    .set_state_for_job(
                        meta.build_id,
                        job_id,
                        attempt,
                        &meta.name,
                        ArtifactState::Missing,
                    )
                    .await;
            }
            return Err(ApiError::conflict(error.to_string()));
        }
    };
    let body = Body::from_stream(stream.map(|result| result.map(Bytes::from)));
    let mut response = (StatusCode::OK, body).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        "application/octet-stream".parse().unwrap(),
    );
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        meta.size.to_string().parse().unwrap(),
    );
    response.headers_mut().insert(
        header::HeaderName::from_static("x-sisyphus-sha256"),
        meta.sha256.parse().unwrap(),
    );
    Ok(response)
}

async fn agent_download(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((job_id, source, name)): Path<(i64, String, String)>,
) -> Result<Response, ApiError> {
    let (store, job) = agent_job(&runtime, &headers, job_id).await?;
    if !declared_download(&store, &job, &source, &name).await? {
        return Err(ApiError::resource_not_found("依赖产物不在下载声明内"));
    }
    let jobs = store.execution().jobs_by_build(job.build_id).await?;
    let source_jobs = jobs
        .iter()
        .filter(|item| item.name == source)
        .collect::<Vec<_>>();
    if source_jobs.is_empty() {
        return Err(ApiError::resource_not_found("来源任务不存在"));
    }
    let persistence = super::persistence(&runtime).await?;
    let repo = metadata(&runtime, &persistence);
    if let Some(set) = repo
        .list_sets(job.build_id)
        .await?
        .into_iter()
        .filter(|set| set.name == name && source_jobs.iter().any(|item| item.id == set.job_id))
        .max_by_key(|set| set.attempt)
    {
        return Ok(json_response(set_response(&runtime, &repo, set).await?));
    }
    let mut source_jobs = source_jobs;
    source_jobs.sort_by_key(|item| std::cmp::Reverse(item.attempt));
    let mut meta = None;
    for source_job in source_jobs {
        if let Some(found) = repo
            .find_for_job(job.build_id, source_job.id, source_job.attempt, &name)
            .await?
            && found.state != ArtifactState::Pending
        {
            meta = Some(found);
            break;
        }
    }
    if meta.is_none()
        && let Some(legacy) = repo.find(job.build_id, &name).await?
        && legacy.job_id.is_none()
    {
        meta = Some(legacy);
    }
    let meta = meta.ok_or_else(|| ApiError::resource_not_found("依赖产物尚未上传"))?;
    if name.starts_with(".set-") {
        return Err(ApiError::resource_not_found(
            "目录产物只能在整组 ready 后读取",
        ));
    }
    artifact_response(&runtime, &repo, meta).await
}

async fn list(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((project, pipeline, number)): Path<(String, String, i64)>,
) -> Result<Response, ApiError> {
    let (_store, build) = build_access(
        &runtime,
        &headers,
        &project,
        &pipeline,
        number,
        Permission::View,
    )
    .await?;
    let persistence = super::persistence(&runtime).await?;
    let items = metadata(&runtime, &persistence).list_with_created_at(build.id).await?.into_iter()
        .map(|entry| json!({"name":entry.meta.name,"size":entry.meta.size,"sha256":entry.meta.sha256,
            "created_at":entry.created_at,"backend":entry.meta.backend.as_str(),
            "job_id":entry.meta.job_id,"attempt":entry.meta.attempt,"state":entry.meta.state.as_str()}))
        .collect::<Vec<_>>();
    Ok(json_response(json!({"items":items})))
}

async fn download(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((project, pipeline, number, artifact)): Path<(String, String, i64, String)>,
) -> Result<Response, ApiError> {
    let (_store, build) = build_access(
        &runtime,
        &headers,
        &project,
        &pipeline,
        number,
        Permission::View,
    )
    .await?;
    let persistence = super::persistence(&runtime).await?;
    let repo = metadata(&runtime, &persistence);
    let meta = repo
        .find(build.id, &artifact)
        .await?
        .ok_or_else(|| ApiError::resource_not_found("产物不存在"))?;
    artifact_response(&runtime, &repo, meta).await
}

use sisyphus_persistence::artifacts::postgres::{
    ArtifactEntryKind, ArtifactMetadataRepo, ArtifactSetEntry, ArtifactSetRow, ArtifactSetState,
};

use crate::api::artifacts::{upload_grant_response, upload_target};
use sisyphus_persistence::artifacts::publication::{
    ArtifactDownload, ArtifactPublication, CompleteUpload,
};
