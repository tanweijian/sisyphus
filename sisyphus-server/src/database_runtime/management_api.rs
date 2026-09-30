//! PostgreSQL Pipeline/Trigger routes retained until the following application
//! seam slice. Project management, authorization, favorites, secrets, SCM and
//! project deletion already use the shared HTTP handlers.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get},
};
use serde_json::{Value, json};
use sisyphus_model::{pipeline::Pipeline, role::Permission};
use sisyphus_store::postgres::ManagementStore;
use sisyphus_store::security::postgres_identity::PostgresIdentity;
use sisyphus_store::{
    projects::{
        repository::Project,
        triggers::{TriggerInput, TriggerKind, TriggerRow},
    },
    security::users::User,
};

use super::{Runtime, authenticated};
use crate::api::auth::{AuthChannel, AuthContext};
use crate::api::csrf;
use crate::api::error::ApiError;
use crate::api::error::parse_body;
use crate::api::pipelines::PipelineDefinitionPayload;
use crate::api::pipelines::PipelineDefinitionResponse;
use crate::api::pipelines::PipelineListItemResponse;
use crate::api::pipelines::PipelineListResponse;
use crate::api::pipelines::SaveDefinitionResponse;
use crate::api::triggers::CreateTriggerRequest;
use crate::api::triggers::PatchTriggerRequest;

pub(super) fn router() -> Router<Runtime> {
    Router::new()
        .route("/auth/tokens", get(list_tokens).post(create_token))
        .route("/auth/tokens/{id}", delete(revoke_token))
        .route("/pipelines", get(list_pipelines))
        .route(
            "/projects/{name}/pipelines/{pipeline}",
            get(get_pipeline).put(put_pipeline),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/triggers",
            get(list_triggers).post(create_trigger),
        )
        .route(
            "/projects/{name}/pipelines/{pipeline}/triggers/{kind}",
            get(get_trigger).patch(patch_trigger),
        )
}

pub(super) async fn context(
    runtime: &Runtime,
    headers: &HeaderMap,
) -> Result<(User, ManagementStore), ApiError> {
    let (_, user) = authenticated(runtime, headers).await?;
    let store = runtime
        .persistence
        .read()
        .await
        .clone()
        .ok_or_else(ApiError::unauthorized)?;
    Ok((user, store.business_management()))
}

fn identity(store: &ManagementStore) -> PostgresIdentity {
    store.identity()
}

fn require_write(headers: &HeaderMap) -> Result<(), ApiError> {
    if csrf::cookie_write_allowed(headers) {
        Ok(())
    } else {
        Err(ApiError::csrf_rejected())
    }
}

async fn list_tokens(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
) -> Result<Json<Vec<crate::api::tokens::TokenResponse>>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    let auth = pat_auth_context(&user);
    crate::api::tokens::list_with_app(
        &crate::application::pat::Application::postgres(identity(&store)),
        &auth,
    )
    .await
}

async fn create_token(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<crate::api::tokens::CreatedTokenResponse>), ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    require_write(&headers)?;
    let req: crate::api::tokens::CreateTokenRequest = parse_body(&body)?;
    crate::api::tokens::create_with_app(
        &crate::application::pat::Application::postgres(identity(&store)),
        &pat_auth_context(&user),
        req,
    )
    .await
}

async fn revoke_token(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    require_write(&headers)?;
    crate::api::tokens::revoke_with_app(
        &crate::application::pat::Application::postgres(identity(&store)),
        &pat_auth_context(&user),
        id,
    )
    .await
}

fn pat_auth_context(user: &User) -> AuthContext {
    AuthContext {
        user_id: user.id,
        username: user.username.clone(),
        is_admin: user.is_admin,
        // The PAT application only needs owner identity; the runtime has
        // already applied the cookie/Bearer authentication policy.
        channel: AuthChannel::Pat,
    }
}

pub(super) async fn project_access(
    store: &ManagementStore,
    user: &User,
    name: &str,
    permission: Permission,
) -> Result<Project, ApiError> {
    let project = store
        .get_project_by_name(name)
        .await?
        .ok_or_else(|| ApiError::resource_not_found(format!("项目 {name} 不存在")))?;
    if !user.is_admin {
        let role = store
            .role_of(project.id, user.id)
            .await?
            .ok_or_else(|| ApiError::resource_not_found(format!("项目 {name} 不存在")))?;
        if !role.satisfies(permission) {
            return Err(ApiError::forbidden("项目权限不足"));
        }
    }
    Ok(project)
}

async fn list_pipelines(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
) -> Result<Json<PipelineListResponse>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    let items: Vec<PipelineListItemResponse> = store
        .list_pipelines(user.is_admin, user.id)
        .await?
        .into_iter()
        .map(Into::into)
        .collect();
    Ok(Json(PipelineListResponse {
        total: items.len() as i64,
        items,
    }))
}

async fn get_pipeline(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((name, pipeline)): Path<(String, String)>,
) -> Result<Json<PipelineDefinitionResponse>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    project_access(&store, &user, &name, Permission::View).await?;
    let row = store.get_pipeline(&name, &pipeline).await?.ok_or_else(|| {
        ApiError::resource_not_found(format!("pipeline {name}/{pipeline} 不存在"))
    })?;
    let definition = serde_json::from_str(&row.definition)
        .map_err(|e| ApiError::internal("definition decode", &e))?;
    Ok(Json(PipelineDefinitionResponse {
        definition: PipelineDefinitionPayload(definition),
        revision: row.revision,
        operator: row.operator,
        updated_at: row.updated_at,
    }))
}

async fn put_pipeline(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((name, pipeline)): Path<(String, String)>,
    body: Bytes,
) -> Result<Json<SaveDefinitionResponse>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    project_access(&store, &user, &name, Permission::Manage).await?;
    require_write(&headers)?;
    let definition: Pipeline = parse_body(&body)?;
    let conditional = headers
        .get(axum::http::header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() == "*");
    let revision = if conditional {
        store
            .create_pipeline_if_absent(&name, &pipeline, &definition, &user.username)
            .await?
    } else {
        store
            .save_pipeline(&name, &pipeline, &definition, &user.username)
            .await?
    };
    Ok(Json(SaveDefinitionResponse {
        revision: revision.number,
        operator: revision.operator,
        updated_at: revision.at_ms,
    }))
}

fn trigger_kind(value: &str) -> Result<TriggerKind, ApiError> {
    match value {
        "cron" => Ok(TriggerKind::Cron),
        "poll" => Ok(TriggerKind::Poll),
        _ => Err(ApiError::resource_not_found(format!(
            "触发器类型 {value} 不存在"
        ))),
    }
}

fn trigger_response(row: TriggerRow) -> Result<Value, ApiError> {
    let spec: Value = serde_json::from_str(&row.spec)
        .map_err(|e| ApiError::internal("trigger spec decode", &e))?;
    Ok(
        json!({"kind":row.kind.as_str(),"spec":spec,"enabled":row.enabled,"baseline_commit":row.baseline_commit,
        "last_probe_at":row.last_probe_at,"last_probe_error":row.last_probe_error,"created_at":row.created_at,"updated_at":row.updated_at}),
    )
}

fn trigger_spec(
    runtime: &Runtime,
    kind: TriggerKind,
    cron: Option<&crate::api::triggers::CronSpecDto>,
    poll: Option<&crate::api::triggers::PollSpecInputDto>,
) -> Result<String, ApiError> {
    match kind {
        TriggerKind::Cron => {
            let cron = cron.ok_or_else(|| ApiError::validation("缺少 cron 配置", vec![]))?;
            let spec = crate::trigger::CronSpec {
                expr: cron.expr.clone(),
            };
            spec.validate()
                .map_err(|e| ApiError::validation(e.to_string(), vec![]))?;
            Ok(spec.to_json())
        }
        TriggerKind::Poll => {
            let interval = poll
                .and_then(|p| p.interval_minutes)
                .unwrap_or(runtime.config.poll_interval_minutes);
            let spec = crate::trigger::PollSpec {
                interval_minutes: interval,
            };
            spec.validate()
                .map_err(|e| ApiError::validation(e.to_string(), vec![]))?;
            Ok(spec.to_json())
        }
    }
}

async fn trigger_context(
    runtime: &Runtime,
    headers: &HeaderMap,
    name: &str,
    pipeline: &str,
) -> Result<(User, ManagementStore, Project), ApiError> {
    let (user, store) = context(runtime, headers).await?;
    let project = project_access(&store, &user, name, Permission::Manage).await?;
    if store.get_pipeline(name, pipeline).await?.is_none() {
        return Err(ApiError::resource_not_found(format!(
            "pipeline {name}/{pipeline} 不存在"
        )));
    }
    Ok((user, store, project))
}

async fn list_triggers(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((name, pipeline)): Path<(String, String)>,
) -> Result<Json<Vec<Value>>, ApiError> {
    let (_, store, project) = trigger_context(&runtime, &headers, &name, &pipeline).await?;
    Ok(Json(
        store
            .list_pipeline_triggers(project.id, &pipeline)
            .await?
            .into_iter()
            .map(trigger_response)
            .collect::<Result<_, _>>()?,
    ))
}

async fn create_trigger(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((name, pipeline)): Path<(String, String)>,
    body: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (_, store, project) = trigger_context(&runtime, &headers, &name, &pipeline).await?;
    require_write(&headers)?;
    let req: CreateTriggerRequest = parse_body(&body)?;
    let kind = match req.kind {
        crate::api::triggers::TriggerKindDto::Cron => TriggerKind::Cron,
        crate::api::triggers::TriggerKindDto::Poll => TriggerKind::Poll,
    };
    if kind == TriggerKind::Poll
        && project.scm_type == sisyphus_store::projects::repository::ScmType::None
    {
        return Err(ApiError::validation(
            "无 SCM 项目不支持 poll 触发器",
            vec![],
        ));
    }
    let spec = trigger_spec(&runtime, kind, req.cron.as_ref(), req.poll.as_ref())?;
    let row = store
        .create_trigger(TriggerInput {
            project_id: project.id,
            pipeline_name: pipeline,
            kind,
            spec,
            enabled: req.enabled.unwrap_or(true),
        })
        .await?;
    Ok((StatusCode::CREATED, Json(trigger_response(row)?)))
}

async fn get_trigger(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((name, pipeline, kind)): Path<(String, String, String)>,
) -> Result<Json<Value>, ApiError> {
    let (_, store, project) = trigger_context(&runtime, &headers, &name, &pipeline).await?;
    let row = store
        .get_trigger_by_key(project.id, &pipeline, trigger_kind(&kind)?)
        .await?
        .ok_or_else(|| ApiError::resource_not_found(format!("触发器 {pipeline}/{kind} 不存在")))?;
    Ok(Json(trigger_response(row)?))
}

async fn patch_trigger(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((name, pipeline, kind)): Path<(String, String, String)>,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let (_, store, project) = trigger_context(&runtime, &headers, &name, &pipeline).await?;
    require_write(&headers)?;
    let kind = trigger_kind(&kind)?;
    let row = store
        .get_trigger_by_key(project.id, &pipeline, kind)
        .await?
        .ok_or_else(|| ApiError::resource_not_found("触发器不存在"))?;
    let req: PatchTriggerRequest = parse_body(&body)?;
    if (kind == TriggerKind::Cron && req.poll.is_some())
        || (kind == TriggerKind::Poll && req.cron.is_some())
    {
        return Err(ApiError::validation("触发器配置类型不匹配", vec![]));
    }
    let spec = match kind {
        TriggerKind::Cron if req.cron.is_some() => {
            Some(trigger_spec(&runtime, kind, req.cron.as_ref(), None)?)
        }
        TriggerKind::Poll if req.poll.is_some() => {
            Some(trigger_spec(&runtime, kind, None, req.poll.as_ref())?)
        }
        _ => None,
    };
    store
        .update_trigger(row.id, spec.as_deref(), req.enabled)
        .await?;
    if kind == TriggerKind::Poll && !row.enabled && req.enabled == Some(true) {
        store.reset_trigger_baseline(row.id).await?;
    }
    Ok(Json(trigger_response(
        store
            .get_trigger(row.id)
            .await?
            .ok_or_else(ApiError::not_found)?,
    )?))
}
