//! PostgreSQL Agent and execution REST surface.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use sisyphus_persistence::agents::postgres::AgentRepo;
use sisyphus_persistence::{
    agents::{AgentRow, NewAgent, VolumeUsage},
    database::StoreError,
    security::audit::AuditEvent,
};

use super::{Runtime, authenticated};
use crate::api::agents::AgentResponse;
use crate::api::agents::CreateAgentRequest;
use crate::api::agents::CreatedAgentResponse;
use crate::api::agents::DiskUsageDto;
use crate::api::agents::PatchAgentRequest;
use crate::api::agents::REGISTER_CODE_TTL_MS;
use crate::api::agents::RegisterAgentRequest;
use crate::api::agents::RegisterAgentResponse;
use crate::api::agents::VersionDto;
use crate::api::agents::VolumeUsageDto;
use crate::api::agents::validate_create;
use crate::api::agents::validate_patch;
use crate::api::agents::validate_register;
use crate::api::csrf;
use crate::api::error::ApiError;
use crate::api::error::parse_body;
use crate::auth::TokenFamily;
use crate::auth::generate_register_code;
use crate::auth::generate_token;
use crate::auth::token_hash;
use sisyphus_persistence::database::now_ms;

pub(super) fn router() -> Router<Runtime> {
    Router::new()
        .route("/agents", get(list_agents).post(create_agent))
        .route("/agents/{name}", get(get_agent).patch(patch_agent))
        .route("/agent/register", post(register_agent))
        .merge(builds::router())
        .merge(upgrades::router())
}

mod builds;
mod upgrades;

pub(super) async fn context(
    runtime: &Runtime,
    headers: &HeaderMap,
) -> Result<(sisyphus_persistence::security::users::User, AgentRepo), ApiError> {
    let (_, user) = authenticated(runtime, headers).await?;
    let store = runtime
        .persistence
        .read()
        .await
        .clone()
        .ok_or_else(ApiError::unauthorized)?;
    Ok((user, store.agents()))
}

pub(super) fn admin(user: &sisyphus_persistence::security::users::User) -> Result<(), ApiError> {
    if user.is_admin {
        Ok(())
    } else {
        Err(ApiError::forbidden("仅全局管理员可执行此操作"))
    }
}

pub(super) fn write_allowed(headers: &HeaderMap) -> Result<(), ApiError> {
    if csrf::cookie_write_allowed(headers) {
        Ok(())
    } else {
        Err(ApiError::csrf_rejected())
    }
}

pub(super) async fn response(store: &AgentRepo, row: AgentRow) -> Result<AgentResponse, ApiError> {
    let active_jobs = store.active_jobs_by_agent(row.id).await?;
    let log_buffer = store.latest_agent_log_buffer(row.id).await?;
    let disk_usage = row.disk_usage()?.map(|usage| DiskUsageDto {
        volumes: usage
            .volumes
            .into_iter()
            .map(|v: VolumeUsage| VolumeUsageDto {
                mount_point: v.mount_point,
                total_bytes: v.total_bytes,
                free_bytes: v.free_bytes,
            })
            .collect(),
        cache_bytes: usage.cache_bytes,
        workspace_bytes: usage.workspace_bytes,
    });
    let agent_version = row.agent_version()?.map(VersionDto::from_agent);
    let version_compatible = !row.version_incompatible(&store.server_version())?;
    let draining = row.upgrade_active();
    Ok(AgentResponse {
        name: row.name,
        online: row.online,
        disabled: row.disabled,
        system_labels: serde_json::from_str(&row.system_labels)
            .map_err(StoreError::DefinitionJson)?,
        custom_labels: serde_json::from_str(&row.custom_labels)
            .map_err(StoreError::DefinitionJson)?,
        max_concurrency: row.max_concurrency,
        active_jobs,
        last_seen_at: row.last_seen_at,
        disk_usage,
        log_buffer,
        agent_version,
        version_compatible,
        draining,
        upgrade_phase: row.upgrade_phase,
        upgrade_error: row.upgrade_error,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

async fn create_agent(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<CreatedAgentResponse>), ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    admin(&user)?;
    write_allowed(&headers)?;
    let req: CreateAgentRequest = parse_body(&body)?;
    validate_create(&req)?;
    let name = req.name.trim();
    let custom_labels = serde_json::to_string(&req.custom_labels.unwrap_or_default())
        .map_err(|e| ApiError::internal("agent labels", &e))?;
    for _ in 0..3 {
        let token = generate_token(TokenFamily::Agent);
        let register_code = generate_register_code();
        let created = store
            .create_agent(NewAgent {
                name: name.into(),
                token_hash: token_hash(&token),
                system_labels: "[]".into(),
                custom_labels: custom_labels.clone(),
                max_concurrency: req.max_concurrency.unwrap_or(1),
                register_code_hash: token_hash(&register_code),
                register_code_expires_at: now_ms() + REGISTER_CODE_TTL_MS,
            })
            .await;
        match created {
            Ok(row) => {
                runtime
                    .audit(
                        now_ms(),
                        &user.username,
                        AuditEvent::AgentCreated.as_str(),
                        None,
                        Some(&serde_json::json!({"agent": row.name}).to_string()),
                    )
                    .await?;
                return Ok((
                    StatusCode::CREATED,
                    Json(CreatedAgentResponse {
                        token,
                        register_code,
                        agent: response(&store, row).await?,
                    }),
                ));
            }
            Err(StoreError::Unique(_)) if store.agent_by_name(name).await?.is_none() => continue,
            Err(StoreError::Unique(_)) => {
                return Err(ApiError::conflict(format!("Agent 名已存在：{name}")));
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err(ApiError::internal("agent create", &"连续撞唯一约束"))
}

async fn register_agent(
    State(runtime): State<Runtime>,
    body: Bytes,
) -> Result<Json<RegisterAgentResponse>, ApiError> {
    let req: RegisterAgentRequest = parse_body(&body)?;
    validate_register(&req)?;
    let store = runtime
        .persistence
        .read()
        .await
        .clone()
        .ok_or_else(ApiError::unauthorized)?;
    let execution = store.agents();
    let agent = execution
        .agent_by_register_code(&token_hash(&req.register_code))
        .await?
        .ok_or_else(|| ApiError::resource_not_found("注册码无效"))?;
    if agent.register_code_used {
        return Err(ApiError::conflict("注册码已使用（一次性，兑完作废）"));
    }
    if agent
        .register_code_expires_at
        .is_some_and(|at| now_ms() > at)
    {
        return Err(ApiError::forbidden("注册码已过期，请让管理员重新生成"));
    }
    if agent.disabled {
        return Err(ApiError::forbidden("Agent 已停用，无法注册"));
    }
    let token = generate_token(TokenFamily::Agent);
    if !execution
        .redeem_register_code(agent.id, &token_hash(&token), now_ms())
        .await?
    {
        return Err(ApiError::conflict("注册码已使用（一次性，兑完作废）"));
    }
    super::identity_store(&store)
        .audit(
            now_ms(),
            &agent.name,
            AuditEvent::AgentRegistered.as_str(),
            None,
            Some(&serde_json::json!({"agent": agent.name}).to_string()),
        )
        .await?;
    Ok(Json(RegisterAgentResponse { token }))
}

async fn list_agents(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
) -> Result<Json<Vec<AgentResponse>>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    admin(&user)?;
    let mut result = Vec::new();
    for row in store.list_agents().await? {
        result.push(response(&store, row).await?);
    }
    Ok(Json(result))
}

async fn get_agent(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<Json<AgentResponse>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    admin(&user)?;
    let row = store
        .agent_by_name(&name)
        .await?
        .ok_or_else(|| ApiError::resource_not_found(format!("Agent {name} 不存在")))?;
    Ok(Json(response(&store, row).await?))
}

async fn patch_agent(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(name): Path<String>,
    body: Bytes,
) -> Result<Json<AgentResponse>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    admin(&user)?;
    write_allowed(&headers)?;
    let req: PatchAgentRequest = parse_body(&body)?;
    validate_patch(&req)?;
    let row = store
        .agent_by_name(&name)
        .await?
        .ok_or_else(|| ApiError::resource_not_found(format!("Agent {name} 不存在")))?;
    if let Some(disabled) = req.disabled {
        store.set_agent_disabled(row.id, disabled).await?;
        let event = if disabled {
            AuditEvent::AgentDisabled
        } else {
            AuditEvent::AgentEnabled
        };
        runtime
            .audit(
                now_ms(),
                &user.username,
                event.as_str(),
                None,
                Some(&serde_json::json!({"agent": row.name}).to_string()),
            )
            .await?;
    }
    if req.max_concurrency.is_some() || req.custom_labels.is_some() {
        let labels = match req.custom_labels {
            Some(labels) => serde_json::to_string(&labels)
                .map_err(|e| ApiError::internal("agent labels", &e))?,
            None => row.custom_labels.clone(),
        };
        store
            .update_agent(
                row.id,
                req.max_concurrency.unwrap_or(row.max_concurrency),
                &labels,
            )
            .await?;
    }
    let updated = store.agent(row.id).await?.expect("updated agent exists");
    Ok(Json(response(&store, updated).await?))
}
