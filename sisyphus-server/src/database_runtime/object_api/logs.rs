use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::json;
use sisyphus_model::role::Permission;
use sisyphus_persistence::PostgresPersistence;
use sisyphus_persistence::logs::{self, LogStore, postgres::log_archives::ArchiveIndex};
use tokio::io::AsyncWriteExt;

use super::{
    Runtime, agent_job, authenticated, build_access, job_by_name, json_response, persistence, store,
};
use crate::{
    api::{
        error::ApiError,
        log_archives::{BacklogQuery, LostRequest},
        logs::{ArchiveUploadQuery, LogStreamQuery},
    },
    config::LogArchiveBackend,
};

#[derive(Deserialize)]
struct GrantRequest {
    index: ArchiveIndex,
}

pub(super) fn router() -> Router<Runtime> {
    Router::new()
        .route("/agent/log-archives/{job_id}/{attempt}", post(upload_archive))
        .route("/agent/log-archives/{job_id}/{attempt}/upload-url", post(grant_archive))
        .route("/agent/log-archives/{job_id}/{attempt}/complete", post(complete_archive))
        .route("/log-archives", get(backlog))
        .route("/log-archives/{job_id}/{attempt}/lost", post(mark_lost))
        .route("/projects/{name}/pipelines/{pipeline}/builds/{number}/jobs/{job}/attempts/{attempt}/logs/status", get(status))
        .route("/projects/{name}/pipelines/{pipeline}/builds/{number}/jobs/{job}/attempts/{attempt}/logs", get(download))
        .route("/projects/{name}/pipelines/{pipeline}/builds/{number}/jobs/{job}/attempts/{attempt}/logs/stream", get(stream))
}

async fn own_archive(
    runtime: &Runtime,
    headers: &HeaderMap,
    job_id: i64,
    attempt: i32,
) -> Result<sisyphus_storage::postgres::PgStore, ApiError> {
    let (store, job) = agent_job(runtime, headers, job_id).await?;
    if job.attempt != attempt {
        return Err(ApiError::resource_not_found("任务不存在"));
    }
    Ok(store)
}

async fn grant_archive(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((job_id, attempt)): Path<(i64, i32)>,
    Json(request): Json<GrantRequest>,
) -> Result<Response, ApiError> {
    let store = own_archive(&runtime, &headers, job_id, attempt).await?;
    let archives =
        PostgresPersistence::log_archives_from_legacy_store(&store, &runtime.config.data_dir)
            .with_s3(runtime.s3.clone());
    if archives
        .status(job_id, attempt)
        .await?
        .is_some_and(|row| row.state == "lost")
    {
        return Ok(json_response(json!({"backend":"local","state":"lost"})));
    }
    archives
        .record_execution_end(job_id, attempt, request.index.execution_finished_at_ms)
        .await?;
    if runtime.config.log_archive_backend == LogArchiveBackend::Local {
        archives
            .record_local_summary(job_id, attempt, &request.index)
            .await?;
        return Ok(json_response(json!({"backend":"local","state":"pending"})));
    }
    let s3 = runtime
        .s3
        .as_ref()
        .ok_or_else(|| ApiError::conflict("S3 日志后端未配置"))?;
    let key = archives
        .grant_s3(job_id, attempt, s3.prefix(), &request.index)
        .await?;
    let url = key
        .map(|key| s3.presign_put(&key, 300))
        .transpose()
        .map_err(|e| ApiError::internal("签发归档直传 URL", &e))?;
    Ok(json_response(
        json!({"backend":"s3","state":if url.is_some() {"pending"} else {"ready"},"url":url}),
    ))
}

async fn complete_archive(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((job_id, attempt)): Path<(i64, i32)>,
) -> Result<Response, ApiError> {
    let store = own_archive(&runtime, &headers, job_id, attempt).await?;
    let limits = runtime.config.artifact_transfer_limits;
    PostgresPersistence::log_archives_from_legacy_store(&store, &runtime.config.data_dir)
        .with_s3(runtime.s3.clone())
        .publish_s3(
            job_id,
            attempt,
            limits.copy_object_limit,
            limits.copy_part_size,
        )
        .await?;
    Ok(json_response(
        json!({"job_id":job_id,"attempt":attempt,"state":"ready"}),
    ))
}

async fn upload_archive(
    State(runtime): State<Runtime>,
    Path((job_id, attempt)): Path<(i64, i32)>,
    Query(query): Query<ArchiveUploadQuery>,
    request: Request,
) -> Result<Response, ApiError> {
    if runtime.config.log_archive_backend != LogArchiveBackend::Local {
        return Err(ApiError::conflict("当前日志归档后端为 S3"));
    }
    let store = own_archive(&runtime, request.headers(), job_id, attempt).await?;
    let archives =
        PostgresPersistence::log_archives_from_legacy_store(&store, &runtime.config.data_dir);
    let index_raw = request
        .headers()
        .get("x-sisyphus-archive-index")
        .ok_or_else(|| ApiError::validation("日志归档索引缺失", vec![]))?
        .to_str()
        .map_err(|_| ApiError::validation("日志归档索引非法", vec![]))?;
    let index: ArchiveIndex = serde_json::from_str(index_raw)
        .map_err(|_| ApiError::validation("日志归档索引非法", vec![]))?;
    archives
        .record_execution_end(job_id, attempt, index.execution_finished_at_ms)
        .await?;
    let tmp_dir = archives.root().join("tmp");
    tokio::fs::create_dir_all(&tmp_dir)
        .await
        .map_err(|e| ApiError::internal("创建归档目录", &e))?;
    let temp = tmp_dir.join(format!(
        "{job_id}-{attempt}-{}.upload",
        sisyphus_storage::database::now_ms()
    ));
    let mut file = tokio::fs::File::create(&temp)
        .await
        .map_err(|e| ApiError::internal("创建归档临时文件", &e))?;
    let mut chunks = request.into_body().into_data_stream();
    while let Some(chunk) = chunks.next().await {
        file.write_all(&chunk.map_err(|e| ApiError::internal("接收归档", &e))?)
            .await
            .map_err(|e| ApiError::internal("写入归档", &e))?;
    }
    file.sync_all()
        .await
        .map_err(|e| ApiError::internal("同步归档", &e))?;
    if let Err(error) = archives
        .publish(job_id, attempt, &temp, query.size, &query.sha256, &index)
        .await
    {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(ApiError::conflict(error.to_string()));
    }
    Ok(json_response(
        json!({"job_id":job_id,"attempt":attempt,"state":"ready"}),
    ))
}

async fn backlog(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Query(query): Query<BacklogQuery>,
) -> Result<Response, ApiError> {
    let (_, user) = authenticated(&runtime, &headers).await?;
    if !user.is_admin {
        return Err(ApiError::forbidden("仅全局管理员可执行此操作"));
    }
    let store = store(&runtime).await?;
    Ok(Json(
        PostgresPersistence::log_archives_from_legacy_store(&store, &runtime.config.data_dir)
            .backlog(query.agent.as_deref(), query.offset.unwrap_or(0))
            .await?,
    )
    .into_response())
}

async fn mark_lost(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((job_id, attempt)): Path<(i64, i32)>,
    Json(request): Json<LostRequest>,
) -> Result<Response, ApiError> {
    let (_, user) = authenticated(&runtime, &headers).await?;
    if !user.is_admin {
        return Err(ApiError::forbidden("仅全局管理员可执行此操作"));
    }
    if !crate::api::csrf::cookie_write_allowed(&headers) {
        return Err(ApiError::csrf_rejected());
    }
    let reason = request.reason.trim();
    if reason.is_empty() || reason.len() > 2000 {
        return Err(ApiError::validation("必须填写丢失原因", vec![]));
    }
    let store = store(&runtime).await?;
    let archives =
        PostgresPersistence::log_archives_from_legacy_store(&store, &runtime.config.data_dir);
    sisyphus_persistence::PostgresPersistence::mark_log_archive_lost(
        &store,
        job_id,
        attempt,
        reason,
        &user.username,
    )
    .await?;
    if let Err(error) = persistence(&runtime)
        .await?
        .cleanup_lost_archives(runtime.s3.as_deref())
        .await
    {
        tracing::warn!(job_id, attempt, %error, "丢失归档正文清理失败，保留墓碑待重试");
    }
    Ok(Json(archives.status(job_id, attempt).await?).into_response())
}

async fn user_job(
    runtime: &Runtime,
    headers: &HeaderMap,
    project: &str,
    pipeline: &str,
    number: i64,
    name: &str,
    attempt: i32,
) -> Result<
    (
        sisyphus_storage::postgres::PgStore,
        sisyphus_storage::execution::jobs::JobRow,
    ),
    ApiError,
> {
    let (store, build) = build_access(
        runtime,
        headers,
        project,
        pipeline,
        number,
        Permission::View,
    )
    .await?;
    let job = job_by_name(&store, &build, name, attempt).await?;
    Ok((store, job))
}

async fn status(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((project, pipeline, number, name, attempt)): Path<(String, String, i64, String, i32)>,
) -> Result<Response, ApiError> {
    let (store, job) = user_job(
        &runtime, &headers, &project, &pipeline, number, &name, attempt,
    )
    .await?;
    Ok(Json(
        PostgresPersistence::log_archives_from_legacy_store(&store, &runtime.config.data_dir)
            .status(job.id, attempt)
            .await?,
    )
    .into_response())
}

async fn download(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((project, pipeline, number, name, attempt)): Path<(String, String, i64, String, i32)>,
) -> Result<Response, ApiError> {
    let (store, job) = user_job(
        &runtime, &headers, &project, &pipeline, number, &name, attempt,
    )
    .await?;
    let archives =
        PostgresPersistence::log_archives_from_legacy_store(&store, &runtime.config.data_dir)
            .with_s3(runtime.s3.clone());
    if let Some(status) = archives.status(job.id, attempt).await?
        && status.state == "lost"
    {
        return Err(ApiError::conflict(format!(
            "日志不可用：{}",
            status
                .lost_reason
                .unwrap_or_else(|| "permanently_lost".into())
        )));
    }
    if let Some(stream) = archives.stream_plain(job.id, attempt).await? {
        let body = Body::from_stream(stream.map(|value| value.map(axum::body::Bytes::from)));
        return Ok((
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            body,
        )
            .into_response());
    }
    let loc = logs::location(job.build_id, job.id, attempt);
    let mut events = Vec::new();
    for chunk in PostgresPersistence::log_chunks_from_legacy_store(&store)
        .read_from(loc, 0)
        .await?
    {
        if let Ok(mut decoded) = logs::decode_chunk(&chunk) {
            events.append(&mut decoded);
        }
    }
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        logs::render_plain(&events),
    )
        .into_response())
}

struct LogSubscription {
    sessions: super::super::execution_grpc::PgSessions,
    agent_id: i64,
    job_id: i64,
    attempt: i32,
}

impl Drop for LogSubscription {
    fn drop(&mut self) {
        let sessions = self.sessions.clone();
        let (agent_id, job_id, attempt) = (self.agent_id, self.job_id, self.attempt);
        tokio::spawn(async move { sessions.unsubscribe_log(agent_id, job_id, attempt).await });
    }
}

struct Tail {
    store: sisyphus_storage::postgres::PgStore,
    data_dir: std::path::PathBuf,
    s3: Option<std::sync::Arc<sisyphus_storage::object_store::S3Client>>,
    loc: logs::LogLocation,
    cursor: u64,
    queued: std::collections::VecDeque<Event>,
    finished: bool,
    _subscription: Option<LogSubscription>,
}

async fn stream(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Query(query): Query<LogStreamQuery>,
    Path((project, pipeline, number, name, attempt)): Path<(String, String, i64, String, i32)>,
) -> Result<Response, ApiError> {
    let (store, job) = user_job(
        &runtime, &headers, &project, &pipeline, number, &name, attempt,
    )
    .await?;
    let from = match headers.get("last-event-id") {
        Some(value) => value
            .to_str()
            .ok()
            .and_then(|text| text.parse::<u64>().ok())
            .ok_or_else(|| ApiError::validation("Last-Event-ID 非法", vec![]))?
            .saturating_add(1),
        None => query
            .from
            .as_deref()
            .unwrap_or("0")
            .parse::<u64>()
            .map_err(|_| ApiError::validation("from 非法", vec![]))?,
    };
    let archive =
        PostgresPersistence::log_archives_from_legacy_store(&store, &runtime.config.data_dir);
    if let Some(status) = archive.status(job.id, attempt).await?
        && status.state == "lost"
    {
        let event = Event::default().event("log_unavailable")
            .json_data(json!({"type":"log_unavailable","reason":status.lost_reason.unwrap_or_else(|| "permanently_lost".into())})).unwrap();
        return Ok(
            Sse::new(futures::stream::iter([Ok::<_, std::io::Error>(event)])).into_response(),
        );
    }
    let online = if let Some(agent_id) = job.agent_id {
        runtime
            .sessions
            .subscribe_log(agent_id, job.id, attempt, from)
            .await
    } else {
        false
    };
    let mut queued = std::collections::VecDeque::new();
    if !online && !job.status.is_terminal() {
        queued.push_back(
            Event::default()
                .event("log_unavailable")
                .json_data(json!({"type":"log_unavailable","reason":"agent_offline"}))
                .unwrap(),
        );
    }
    let tail = Tail {
        store,
        data_dir: runtime.config.data_dir.clone(),
        s3: runtime.s3.clone(),
        loc: logs::location(job.build_id, job.id, attempt),
        cursor: from,
        queued,
        finished: false,
        _subscription: job.agent_id.map(|agent_id| LogSubscription {
            sessions: runtime.sessions.clone(),
            agent_id,
            job_id: job.id,
            attempt,
        }),
    };
    let stream = futures::stream::unfold(tail, |mut tail| async move {
        loop {
            if let Some(event) = tail.queued.pop_front() {
                return Some((Ok::<_, std::io::Error>(event), tail));
            }
            if tail.finished {
                return None;
            }
            let archives =
                PostgresPersistence::log_archives_from_legacy_store(&tail.store, &tail.data_dir)
                    .with_s3(tail.s3.clone());
            if let Ok(Some(status)) = archives.status(tail.loc.job_id, tail.loc.attempt).await
                && status.state == "lost"
            {
                tail.finished = true;
                let event = Event::default().event("log_unavailable")
                    .json_data(json!({"type":"log_unavailable","reason":status.lost_reason.unwrap_or_else(|| "permanently_lost".into())})).unwrap();
                return Some((Ok(event), tail));
            }
            let chunks = PostgresPersistence::log_chunks_from_legacy_store(&tail.store)
                .with_archive(archives)
                .read_from(tail.loc, tail.cursor)
                .await;
            match chunks {
                Ok(chunks) => {
                    for chunk in chunks {
                        if let Ok(events) = logs::decode_chunk(&chunk) {
                            for event in events {
                                if event.seq() < tail.cursor {
                                    continue;
                                }
                                tail.cursor = event.seq().saturating_add(1);
                                let kind = match event {
                                    logs::LogStreamEvent::Output { .. } => "output",
                                    logs::LogStreamEvent::StepStart { .. } => "step_start",
                                    logs::LogStreamEvent::StepEnd { .. } => "step_end",
                                    logs::LogStreamEvent::Truncated { .. } => "truncated",
                                };
                                tail.queued.push_back(
                                    Event::default()
                                        .event(kind)
                                        .id(event.seq().to_string())
                                        .json_data(event)
                                        .unwrap(),
                                );
                            }
                        }
                    }
                }
                Err(error) => {
                    tail.finished = true;
                    return Some((Err(std::io::Error::other(error.to_string())), tail));
                }
            }
            if !tail.queued.is_empty() {
                continue;
            }
            if let Ok(Some(job)) = tail.store.execution().job(tail.loc.job_id).await
                && job.status.is_terminal()
            {
                tail.finished = true;
                let end =
                    crate::logs::JobEndEvent::new(tail.cursor, job.status.as_str(), job.exit_code);
                return Some((
                    Ok(Event::default()
                        .event("job_end")
                        .id(tail.cursor.to_string())
                        .json_data(end)
                        .unwrap()),
                    tail,
                ));
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    });
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response())
}
