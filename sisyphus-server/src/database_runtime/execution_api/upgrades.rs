use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use futures::StreamExt;
use sisyphus_proto::agent::{ChannelMessage, channel_message::Kind};
use sisyphus_storage::{
    agents::{
        LocalDiskUpgradePackageStore, PendingUpgrade, UpgradePackageMeta, validate_package_name,
    },
    security::audit::AuditEvent,
};

use super::{Runtime, admin, context, response, write_allowed};
use crate::{
    api::{
        agents::{
            AgentResponse, UpgradeCommandRequest, UpgradeIssuedSummary, validate_upgrade_request,
        },
        error::{ApiError, parse_body},
        upgrade_packages::{
            UpgradePackageResponse, agent_download_path, filename_from_headers, name_invalid,
            parse_package_filename, to_response,
        },
    },
    auth::token_hash,
    store::now_ms,
};

pub(super) fn router() -> Router<Runtime> {
    Router::new()
        .route("/upgrade-packages", get(list).post(upload))
        .route("/upgrade-packages/{package_name}", delete(remove))
        .route("/agent/upgrade-packages/{package_name}", get(download))
        .route("/agents/upgrade", post(upgrade_all))
        .route("/agents/{name}/upgrade", post(upgrade_one))
}

fn files(runtime: &Runtime) -> LocalDiskUpgradePackageStore {
    LocalDiskUpgradePackageStore::new(
        runtime
            .config
            .data_dir
            .join(crate::config::UPGRADE_PACKAGES_DIR),
    )
}

async fn upload(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    body: Body,
) -> Result<(StatusCode, Json<UpgradePackageResponse>), ApiError> {
    let (user, execution) = context(&runtime, &headers).await?;
    admin(&user)?;
    write_allowed(&headers)?;
    let name = filename_from_headers(&headers)?;
    validate_package_name(&name).map_err(name_invalid)?;
    let (version, target_os, target_arch) = parse_package_filename(&name)?;
    let server = execution.server_version();
    if version.too_old(&server) || version.too_new(&server) {
        return Err(ApiError::conflict("升级包版本在兼容窗口外"));
    }
    let stream = body
        .into_data_stream()
        .map(|result| {
            result
                .map(|bytes| bytes.to_vec())
                .map_err(std::io::Error::other)
        })
        .boxed();
    let bytes = files(&runtime)
        .store(&name, stream)
        .await
        .map_err(|error| ApiError::internal("升级包落盘", &error))?;
    let meta = UpgradePackageMeta {
        package_name: name,
        version,
        target_os,
        target_arch,
        size: bytes.size,
        sha256: bytes.sha256,
        created_at: now_ms(),
    };
    execution.record_upgrade_package(&meta).await?;
    runtime
        .postgres
        .read()
        .await
        .as_ref()
        .expect("ready")
        .management()
        .audit(
            now_ms(),
            &user.username,
            AuditEvent::UpgradePackageUploaded.as_str(),
            None,
            Some(&serde_json::json!({"package": meta.package_name}).to_string()),
        )
        .await?;
    Ok((StatusCode::CREATED, Json(to_response(meta))))
}

async fn list(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
) -> Result<Json<Vec<UpgradePackageResponse>>, ApiError> {
    let (user, execution) = context(&runtime, &headers).await?;
    admin(&user)?;
    Ok(Json(
        execution
            .upgrade_packages()
            .await?
            .into_iter()
            .map(to_response)
            .collect(),
    ))
}

async fn remove(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    let (user, execution) = context(&runtime, &headers).await?;
    admin(&user)?;
    write_allowed(&headers)?;
    if !execution.delete_upgrade_package(&name).await? {
        return Err(ApiError::resource_not_found(format!(
            "升级包 {name} 不存在"
        )));
    }
    let _ = files(&runtime).delete(&name).await;
    runtime
        .postgres
        .read()
        .await
        .as_ref()
        .expect("ready")
        .management()
        .audit(
            now_ms(),
            &user.username,
            AuditEvent::UpgradePackageDeleted.as_str(),
            None,
            Some(&serde_json::json!({"package": name}).to_string()),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn download(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<Response, ApiError> {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            value
                .strip_prefix("Bearer ")
                .or_else(|| value.strip_prefix("bearer "))
        })
        .filter(|value| value.starts_with("sisa_"))
        .ok_or_else(ApiError::unauthorized)?;
    let store = runtime
        .postgres
        .read()
        .await
        .clone()
        .ok_or_else(ApiError::unauthorized)?;
    let execution = store.execution();
    execution
        .agent_by_token(&token_hash(bearer))
        .await?
        .ok_or_else(ApiError::unauthorized)?;
    let meta = execution
        .upgrade_package(&name)
        .await?
        .ok_or_else(|| ApiError::resource_not_found(format!("升级包 {name} 不存在")))?;
    let stream = files(&runtime)
        .open(&name)
        .await
        .map_err(|error| ApiError::internal("升级包读取", &error))?;
    let body = Body::from_stream(stream.map(|result| result.map(Bytes::from)));
    let mut response_headers = HeaderMap::new();
    response_headers.insert(
        header::CONTENT_LENGTH,
        meta.size.to_string().parse().expect("length"),
    );
    response_headers.insert("x-sisyphus-sha256", meta.sha256.parse().expect("sha256"));
    response_headers.insert(
        header::CONTENT_DISPOSITION,
        format!("attachment; filename=\"{name}\"")
            .parse()
            .expect("name"),
    );
    Ok((StatusCode::OK, response_headers, body).into_response())
}

fn command(meta: &UpgradePackageMeta) -> PendingUpgrade {
    PendingUpgrade {
        package_name: meta.package_name.clone(),
        sha256: meta.sha256.clone(),
        download_url: agent_download_path(&meta.package_name),
    }
}

async fn upgrade_all(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<UpgradeIssuedSummary>), ApiError> {
    let (user, execution) = context(&runtime, &headers).await?;
    admin(&user)?;
    write_allowed(&headers)?;
    let req: UpgradeCommandRequest = parse_body(&body)?;
    validate_upgrade_request(&req)?;
    let meta = execution
        .upgrade_package(&req.package_name)
        .await?
        .ok_or_else(|| {
            ApiError::resource_not_found(format!("升级包 {} 不存在", req.package_name))
        })?;
    let pending = command(&meta);
    let mut issued = 0;
    let mut skipped = 0;
    let mut targets = Vec::new();
    for agent in execution.list_agents().await? {
        if agent.disabled {
            continue;
        }
        if agent.agent_version().unwrap_or(None) == Some(meta.version) {
            skipped += 1;
            continue;
        }
        execution.set_pending_upgrade(agent.id, &pending).await?;
        let _ = runtime
            .sessions
            .send(
                agent.id,
                ChannelMessage {
                    kind: Some(Kind::Upgrade(pending.to_upgrade_command())),
                },
            )
            .await;
        issued += 1;
        targets.push(agent.name);
    }
    runtime
        .postgres
        .read()
        .await
        .as_ref()
        .expect("ready")
        .management()
        .audit(
            now_ms(),
            &user.username,
            AuditEvent::UpgradeCommandIssued.as_str(),
            None,
            Some(&serde_json::json!({"package": meta.package_name, "agents": targets}).to_string()),
        )
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(UpgradeIssuedSummary {
            package_name: meta.package_name,
            issued,
            skipped,
        }),
    ))
}

async fn upgrade_one(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(name): Path<String>,
    body: Bytes,
) -> Result<(StatusCode, Json<AgentResponse>), ApiError> {
    let (user, execution) = context(&runtime, &headers).await?;
    admin(&user)?;
    write_allowed(&headers)?;
    let req: UpgradeCommandRequest = parse_body(&body)?;
    validate_upgrade_request(&req)?;
    let agent = execution
        .agent_by_name(&name)
        .await?
        .ok_or_else(|| ApiError::resource_not_found(format!("Agent {name} 不存在")))?;
    let meta = execution
        .upgrade_package(&req.package_name)
        .await?
        .ok_or_else(|| {
            ApiError::resource_not_found(format!("升级包 {} 不存在", req.package_name))
        })?;
    if agent.agent_version().unwrap_or(None) == Some(meta.version) {
        return Err(ApiError::conflict(format!("Agent {name} 已在目标版本")));
    }
    let pending = command(&meta);
    execution.set_pending_upgrade(agent.id, &pending).await?;
    let _ = runtime
        .sessions
        .send(
            agent.id,
            ChannelMessage {
                kind: Some(Kind::Upgrade(pending.to_upgrade_command())),
            },
        )
        .await;
    runtime
        .postgres
        .read()
        .await
        .as_ref()
        .expect("ready")
        .management()
        .audit(
            now_ms(),
            &user.username,
            AuditEvent::UpgradeCommandIssued.as_str(),
            None,
            Some(&serde_json::json!({"package": meta.package_name, "agents": [name]}).to_string()),
        )
        .await?;
    let updated = execution.agent(agent.id).await?.expect("agent exists");
    Ok((
        StatusCode::ACCEPTED,
        Json(response(&execution, updated).await?),
    ))
}
