//! PostgreSQL management routes while execution and object metadata are added
//! by the following backend tickets. The DTOs and authorization policy are
//! shared with the SQLite REST surface.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get, post, put},
};
use serde_json::{Value, json};
use sisyphus_model::{
    pipeline::Pipeline,
    role::{Permission, Role},
};
use sisyphus_persistence::postgres::ManagementStore;
use sisyphus_persistence::security::postgres_identity::PostgresIdentity;
use sisyphus_persistence::{
    projects::{
        repository::{NewProject, Project, UpdateProject},
        triggers::{TriggerInput, TriggerKind, TriggerRow},
    },
    security::users::User,
};

use super::{Runtime, authenticated};
use crate::api::csrf;
use crate::api::error::ApiError;
use crate::api::error::parse_body;
use crate::api::favorites::PipelineFavoriteResponse;
use crate::api::members::MemberAssignment;
use crate::api::members::MemberResponse;
use crate::api::members::RoleDto;
use crate::api::pipelines::PipelineDefinitionPayload;
use crate::api::pipelines::PipelineDefinitionResponse;
use crate::api::pipelines::PipelineListItemResponse;
use crate::api::pipelines::PipelineListResponse;
use crate::api::pipelines::SaveDefinitionResponse;
use crate::api::projects::CreateProjectRequest;
use crate::api::projects::ListProjectsPermission;
use crate::api::projects::ListProjectsQuery;
use crate::api::projects::ProjectDetailResponse;
use crate::api::projects::ProjectResponse;
use crate::api::projects::UpdateProjectRequest;
use crate::api::secrets::PutSecretRequest;
use crate::api::secrets::SecretNameResponse;
use crate::api::smtp_config::SmtpConfigRequest;
use crate::api::smtp_config::SmtpConfigResponse;
use crate::api::smtp_config::SmtpConfigState;
use crate::api::triggers::CreateTriggerRequest;
use crate::api::triggers::PatchTriggerRequest;
use crate::security::ensure_master_key;
use sisyphus_persistence::database::now_ms;

pub(super) fn router() -> Router<Runtime> {
    Router::new()
        .route("/auth/tokens", get(list_tokens).post(create_token))
        .route("/auth/tokens/{id}", delete(revoke_token))
        .route("/projects", get(list_projects).post(create_project))
        .route("/users", get(list_users).post(create_user))
        .route("/users/directory", get(user_directory))
        .route("/users/{name}", axum::routing::patch(patch_user))
        .route("/users/{name}/password", put(reset_user_password))
        .route("/projects/scm-probe", post(scm_probe))
        .route("/projects/scm-branches", post(scm_branches))
        .route("/projects/{name}/test-connection", post(test_connection))
        .route("/project-deletions", get(list_project_deletions))
        .route(
            "/project-deletions/{id}/retry",
            post(retry_project_deletion),
        )
        .route(
            "/projects/{name}",
            get(get_project)
                .patch(update_project)
                .delete(delete_project),
        )
        .route("/pipelines", get(list_pipelines))
        .route(
            "/projects/{name}/pipelines/{pipeline}",
            get(get_pipeline).put(put_pipeline),
        )
        .route(
            "/projects/{name}/members",
            get(list_members).put(replace_members),
        )
        .route("/user/pipeline-favorites", get(list_favorites))
        .route(
            "/user/pipeline-favorites/{name}/{pipeline}",
            put(add_favorite).delete(remove_favorite),
        )
        .route("/projects/{name}/secrets", get(list_secrets))
        .route(
            "/projects/{name}/secrets/{secret}",
            put(put_secret).delete(delete_secret),
        )
        .route("/projects/{name}/scm-credential", put(put_scm_credential))
        .route("/config/smtp", get(get_smtp).put(put_smtp))
        .route("/audit", get(list_audit))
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

fn require_global_admin(user: &User) -> Result<(), ApiError> {
    if user.is_admin {
        Ok(())
    } else {
        Err(ApiError::forbidden("仅全局管理员可执行此操作"))
    }
}

async fn list_tokens(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
) -> Result<Json<Vec<crate::api::tokens::TokenResponse>>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    Ok(Json(
        identity(&store)
            .list_pats(user.id)
            .await?
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}

async fn create_token(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<crate::api::tokens::CreatedTokenResponse>), ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    require_write(&headers)?;
    let req: crate::api::tokens::CreateTokenRequest = parse_body(&body)?;
    let now = now_ms();
    if req.name.trim().is_empty() || req.expires_at.is_some_and(|at| at <= now) {
        return Err(ApiError::validation("令牌输入校验失败", vec![]));
    }
    let token = crate::auth::generate_token(crate::auth::TokenFamily::Pat);
    let row = identity(&store)
        .insert_pat(
            user.id,
            req.name.trim(),
            &crate::auth::token_hash(&token),
            req.expires_at,
            now,
        )
        .await?;
    identity(&store)
        .audit(
            now,
            &user.username,
            "pat_created",
            None,
            Some(&json!({"name": row.name}).to_string()),
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(crate::api::tokens::CreatedTokenResponse {
            token,
            id: row.id,
            name: row.name,
            expires_at: row.expires_at,
            created_at: row.created_at,
        }),
    ))
}

async fn revoke_token(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    require_write(&headers)?;
    let id = id
        .parse::<i64>()
        .map_err(|_| ApiError::resource_not_found("令牌不存在"))?;
    let row = identity(&store)
        .revoke_pat(user.id, id)
        .await?
        .ok_or_else(|| ApiError::resource_not_found("令牌不存在"))?;
    identity(&store)
        .audit(
            now_ms(),
            &user.username,
            "pat_revoked",
            None,
            Some(&json!({"name": row.name}).to_string()),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_users(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
) -> Result<Json<Vec<crate::api::users::UserResponse>>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    require_global_admin(&user)?;
    Ok(Json(
        identity(&store)
            .list_users()
            .await?
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}

async fn create_user(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<crate::api::users::UserResponse>), ApiError> {
    let (actor, store) = context(&runtime, &headers).await?;
    require_global_admin(&actor)?;
    require_write(&headers)?;
    let req: crate::api::users::CreateUserRequest = parse_body(&body)?;
    crate::api::auth::validate_new_account(&req.username, &req.password)?;
    let hash = crate::auth::hash_password(&req.password).await;
    let user = identity(&store)
        .create_user(req.username.trim(), &hash, req.is_admin.unwrap_or(false))
        .await?;
    identity(&store)
        .audit(
            now_ms(),
            &actor.username,
            "user_created",
            None,
            Some(&json!({"username":user.username}).to_string()),
        )
        .await?;
    Ok((StatusCode::CREATED, Json(user.into())))
}

async fn user_directory(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
) -> Result<Json<Vec<crate::api::users::DirectoryEntryResponse>>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    if !user.is_admin && !store.is_any_project_admin(user.id).await? {
        return Err(ApiError::forbidden(
            "用户目录仅项目或全局管理员可读（成员分配用）",
        ));
    }
    Ok(Json(
        identity(&store)
            .list_user_directory()
            .await?
            .into_iter()
            .map(|(id, username)| crate::api::users::DirectoryEntryResponse { id, username })
            .collect(),
    ))
}

async fn patch_user(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(name): Path<String>,
    body: Bytes,
) -> Result<Json<crate::api::users::UserResponse>, ApiError> {
    let (actor, store) = context(&runtime, &headers).await?;
    require_global_admin(&actor)?;
    require_write(&headers)?;
    let req: crate::api::users::PatchUserRequest = parse_body(&body)?;
    let user = identity(&store)
        .user_by_name(&name)
        .await?
        .ok_or_else(|| ApiError::resource_not_found(format!("用户 {name} 不存在")))?;
    let updated = identity(&store)
        .set_user_disabled(user.id, req.disabled)
        .await?
        .ok_or_else(|| ApiError::resource_not_found(format!("用户 {name} 不存在")))?;
    identity(&store)
        .audit(
            now_ms(),
            &actor.username,
            if req.disabled {
                "user_disabled"
            } else {
                "user_enabled"
            },
            None,
            Some(&json!({"username":name}).to_string()),
        )
        .await?;
    Ok(Json(updated.into()))
}

async fn reset_user_password(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(name): Path<String>,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let (actor, store) = context(&runtime, &headers).await?;
    require_global_admin(&actor)?;
    require_write(&headers)?;
    let req: crate::api::users::ResetPasswordRequest = parse_body(&body)?;
    crate::api::auth::validate_new_password("new_password", &req.new_password)?;
    let user = identity(&store)
        .user_by_name(&name)
        .await?
        .ok_or_else(|| ApiError::resource_not_found(format!("用户 {name} 不存在")))?;
    let hash = crate::auth::hash_password(&req.new_password).await;
    identity(&store).set_user_password(user.id, &hash).await?;
    identity(&store)
        .audit(
            now_ms(),
            &actor.username,
            "password_reset",
            None,
            Some(&json!({"username":name}).to_string()),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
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

async fn list_projects(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Query(query): Query<ListProjectsQuery>,
) -> Result<Json<Vec<ProjectResponse>>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    let manageable = matches!(query.permission, Some(ListProjectsPermission::Admin));
    Ok(Json(
        store
            .list_projects(user.is_admin, user.id, manageable)
            .await?
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}

async fn create_project(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<ProjectResponse>), ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    require_global_admin(&user)?;
    require_write(&headers)?;
    let req: CreateProjectRequest = parse_body(&body)?;
    let issues = crate::api::projects::validate_create(&req);
    if !issues.is_empty() {
        return Err(ApiError::validation("项目输入校验失败", issues));
    }
    let scm_username = req
        .scm_username
        .as_ref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let scm_password = req.scm_password.as_deref().filter(|s| !s.is_empty());
    let project = store
        .create_project(NewProject {
            name: req.name.trim().into(),
            scm_type: req.scm_type.into(),
            scm_url: req.scm_url.trim().into(),
            default_branch: req
                .default_branch
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
        })
        .await?;
    identity(&store)
        .audit(
            now_ms(),
            &user.username,
            "project_created",
            Some(&project.name),
            None,
        )
        .await?;
    if scm_username.is_some() || scm_password.is_some() {
        let key = ensure_master_key(&runtime.config.master_key_path)
            .map_err(|e| ApiError::internal("master key", &e))?;
        let ciphertext = scm_password
            .map(|password| crate::security::encrypt(&key, password.as_bytes()))
            .transpose()
            .map_err(|e| ApiError::internal("scm credential encrypt", &e))?;
        store
            .set_scm_credential(
                project.id,
                scm_username,
                ciphertext.as_deref(),
                &user.username,
                now_ms(),
            )
            .await?;
        identity(&store)
            .audit(
                now_ms(),
                &user.username,
                "scm_credential_set",
                Some(&project.name),
                Some(r#"{"action":"set"}"#),
            )
            .await?;
    }
    Ok((StatusCode::CREATED, Json(project.into())))
}

async fn get_project(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<Json<ProjectDetailResponse>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    let project = project_access(&store, &user, &name, Permission::View).await?;
    let role = if user.is_admin {
        Role::Admin
    } else {
        store
            .role_of(project.id, user.id)
            .await?
            .expect("access checked")
    };
    Ok(Json(ProjectDetailResponse {
        project: project.into(),
        effective_role: RoleDto::from(crate::auth::Role::from(role)),
    }))
}

async fn update_project(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(name): Path<String>,
    body: Bytes,
) -> Result<Json<ProjectResponse>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    let project = project_access(&store, &user, &name, Permission::Manage).await?;
    require_write(&headers)?;
    let req: UpdateProjectRequest = parse_body(&body)?;
    let issues = crate::api::projects::validate_update(&project, &req);
    if !issues.is_empty() {
        return Err(ApiError::validation("项目输入校验失败", issues));
    }
    let updated = store
        .update_project(
            project.id,
            &name,
            UpdateProject {
                scm_url: req.scm_url.map(|s| s.trim().to_owned()),
                default_branch: req
                    .default_branch
                    .map(|s| s.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())),
            },
        )
        .await?;
    Ok(Json(updated.into()))
}

async fn delete_project(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<(StatusCode, Json<DeletionJob>), ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    require_global_admin(&user)?;
    require_write(&headers)?;
    let project = store
        .get_project_by_name(&name)
        .await?
        .ok_or_else(|| ApiError::resource_not_found(format!("项目 {name} 不存在")))?;
    let persistence = super::object_api::persistence(&runtime).await?;
    let job = persistence
        .deletions()
        .enqueue_project(project.id, &user.username)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(job)))
}

async fn list_project_deletions(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let (user, _) = context(&runtime, &headers).await?;
    require_global_admin(&user)?;
    let persistence = super::object_api::persistence(&runtime).await?;
    Ok(Json(
        json!({"items": persistence.deletions().list_project_deletions().await?}),
    ))
}

async fn retry_project_deletion(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<(StatusCode, Json<DeletionJob>), ApiError> {
    let (user, _) = context(&runtime, &headers).await?;
    require_global_admin(&user)?;
    require_write(&headers)?;
    let persistence = super::object_api::persistence(&runtime).await?;
    let job = persistence
        .deletions()
        .retry_project(id)
        .await?
        .ok_or_else(|| ApiError::resource_not_found("项目删除任务不存在"))?;
    Ok((StatusCode::ACCEPTED, Json(job)))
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

async fn list_members(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<Json<Vec<MemberResponse>>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    let project = project_access(&store, &user, &name, Permission::Manage).await?;
    Ok(Json(
        store
            .list_members(project.id)
            .await?
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}

async fn replace_members(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(name): Path<String>,
    body: Bytes,
) -> Result<Json<Vec<MemberResponse>>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    let project = project_access(&store, &user, &name, Permission::Manage).await?;
    require_write(&headers)?;
    let assignments: Vec<MemberAssignment> = parse_body(&body)?;
    let mut seen = std::collections::HashSet::new();
    let mut resolved = Vec::with_capacity(assignments.len());
    let mut issues = Vec::new();
    for (i, assignment) in assignments.iter().enumerate() {
        let username = assignment.username.trim();
        if username.is_empty() {
            issues.push(crate::api::error::ValidationIssue {
                path: format!("members[{i}].username"),
                message: "用户名不能为空".into(),
            });
        } else if !seen.insert(username) {
            issues.push(crate::api::error::ValidationIssue {
                path: format!("members[{i}].username"),
                message: format!("成员清单中用户名重复：{username}"),
            });
        } else if let Some(member) = identity(&store).user_by_name(username).await? {
            resolved.push((member.id, sisyphus_model::role::Role::from(assignment.role)));
        } else {
            issues.push(crate::api::error::ValidationIssue {
                path: format!("members[{i}].username"),
                message: format!("用户不存在：{username}"),
            });
        }
    }
    if !issues.is_empty() {
        return Err(ApiError::validation("成员清单校验失败", issues));
    }
    store.replace_members(project.id, &resolved).await?;
    let members = store.list_members(project.id).await?;
    let detail = json!({"members": members.iter().map(|m| json!({"username":m.username,"role":m.role.as_str()})).collect::<Vec<_>>()}).to_string();
    identity(&store)
        .audit(
            now_ms(),
            &user.username,
            "member_roles_changed",
            Some(&project.name),
            Some(&detail),
        )
        .await?;
    Ok(Json(members.into_iter().map(Into::into).collect()))
}

async fn list_favorites(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
) -> Result<Json<Vec<PipelineFavoriteResponse>>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    Ok(Json(
        store
            .list_favorites(user.id, user.is_admin)
            .await?
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}

async fn favorite_target(
    runtime: &Runtime,
    headers: &HeaderMap,
    name: &str,
    pipeline: &str,
) -> Result<(User, ManagementStore, Project), ApiError> {
    let (user, store) = context(runtime, headers).await?;
    let project = project_access(&store, &user, name, Permission::View).await?;
    if store.get_pipeline(name, pipeline).await?.is_none() {
        return Err(ApiError::resource_not_found(format!(
            "pipeline {name}/{pipeline} 不存在"
        )));
    }
    Ok((user, store, project))
}

async fn add_favorite(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((name, pipeline)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let (user, store, project) = favorite_target(&runtime, &headers, &name, &pipeline).await?;
    require_write(&headers)?;
    store.add_favorite(user.id, project.id, &pipeline).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_favorite(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((name, pipeline)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let (user, store, project) = favorite_target(&runtime, &headers, &name, &pipeline).await?;
    require_write(&headers)?;
    store
        .remove_favorite(user.id, project.id, &pipeline)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_secrets(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<Json<Vec<SecretNameResponse>>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    let project = project_access(&store, &user, &name, Permission::Manage).await?;
    Ok(Json(
        store
            .list_secret_names(project.id)
            .await?
            .into_iter()
            .map(|name| SecretNameResponse { name })
            .collect(),
    ))
}

fn validate_secret_name(name: &str) -> Result<(), ApiError> {
    if crate::api::secrets::is_valid_secret_name(name) {
        Ok(())
    } else {
        Err(ApiError::validation(
            "机密名校验失败",
            vec![crate::api::error::ValidationIssue {
                path: "secret".into(),
                message: "机密名须为非空、由字母数字与下划线组成（env 键字符集）".into(),
            }],
        ))
    }
}

async fn put_secret(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((name, secret)): Path<(String, String)>,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    let project = project_access(&store, &user, &name, Permission::Manage).await?;
    require_write(&headers)?;
    validate_secret_name(&secret)?;
    let req: PutSecretRequest = parse_body(&body)?;
    let existed = store.secret_exists(project.id, &secret).await?;
    let key = ensure_master_key(&runtime.config.master_key_path)
        .map_err(|e| ApiError::internal("master key", &e))?;
    let blob = crate::security::encrypt(&key, req.value.as_bytes())
        .map_err(|e| ApiError::internal("secret encrypt", &e))?;
    let now = now_ms();
    store
        .upsert_secret(project.id, &secret, &blob, &user.username, now)
        .await?;
    identity(&store)
        .audit(
            now,
            &user.username,
            if existed {
                "secret_overwritten"
            } else {
                "secret_created"
            },
            Some(&name),
            Some(&json!({"secret":secret}).to_string()),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_secret(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path((name, secret)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    let project = project_access(&store, &user, &name, Permission::Manage).await?;
    require_write(&headers)?;
    validate_secret_name(&secret)?;
    if !store.delete_secret(project.id, &secret).await? {
        return Err(ApiError::resource_not_found(format!(
            "机密不存在：{secret}"
        )));
    }
    identity(&store)
        .audit(
            now_ms(),
            &user.username,
            "secret_deleted",
            Some(&name),
            Some(&json!({"secret":secret}).to_string()),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn put_scm_credential(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(name): Path<String>,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    let project = project_access(&store, &user, &name, Permission::Manage).await?;
    require_write(&headers)?;
    let req: crate::api::scm::ScmCredentialRequest = parse_body(&body)?;
    let username = req
        .username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let password = req.password.as_deref().filter(|s| !s.is_empty());
    let ciphertext = if let Some(password) = password {
        let key = ensure_master_key(&runtime.config.master_key_path)
            .map_err(|e| ApiError::internal("master key", &e))?;
        Some(
            crate::security::encrypt(&key, password.as_bytes())
                .map_err(|e| ApiError::internal("scm credential encrypt", &e))?,
        )
    } else {
        None
    };
    store
        .set_scm_credential(
            project.id,
            username,
            ciphertext.as_deref(),
            &user.username,
            now_ms(),
        )
        .await?;
    let action = if username.is_none() && ciphertext.is_none() {
        "clear"
    } else {
        "set"
    };
    identity(&store)
        .audit(
            now_ms(),
            &user.username,
            "scm_credential_set",
            Some(&name),
            Some(&json!({"action":action}).to_string()),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn scm_probe(
    State(_runtime): State<Runtime>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<crate::api::scm::ScmProbeResponse>, ApiError> {
    let (user, _) = context(&_runtime, &headers).await?;
    require_global_admin(&user)?;
    require_write(&headers)?;
    let req: crate::api::scm::ScmProbeRequest = parse_body(&body)?;
    if req.scm_type != crate::api::projects::ScmTypeDto::None {
        validate_scm_url(&req.scm_url)?;
    }
    let cred = scm_cred(req.username.as_deref(), req.password.as_deref());
    let head = match req.scm_type.into() {
        sisyphus_persistence::projects::repository::ScmType::Git => crate::scm::git_ls_remote_head(
            &req.scm_url,
            cred.as_ref(),
            &crate::scm::ScmBins::default(),
        )
        .await
        .map(|(sha, _)| sha)
        .map_err(scm_probe_error)?,
        sisyphus_persistence::projects::repository::ScmType::Svn => crate::scm::svn_info_revision(
            &req.scm_url,
            cred.as_ref(),
            &crate::scm::ScmBins::default(),
        )
        .await
        .map_err(scm_probe_error)?,
        sisyphus_persistence::projects::repository::ScmType::None => None,
    };
    Ok(Json(crate::api::scm::ScmProbeResponse { head }))
}

async fn scm_branches(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<crate::api::scm::ScmBranchesResponse>, ApiError> {
    let (user, _) = context(&runtime, &headers).await?;
    require_global_admin(&user)?;
    require_write(&headers)?;
    let req: crate::api::scm::ScmBranchesRequest = parse_body(&body)?;
    validate_scm_url(&req.scm_url)?;
    let cred = scm_cred(req.username.as_deref(), req.password.as_deref());
    let (heads, default_branch) = crate::scm::git_ls_remote_branches(
        &req.scm_url,
        cred.as_ref(),
        &crate::scm::ScmBins::default(),
    )
    .await
    .map_err(scm_probe_error)?;
    Ok(Json(crate::api::scm::ScmBranchesResponse {
        branches: heads
            .into_iter()
            .map(|(name, head)| crate::api::scm::ScmBranch { name, head })
            .collect(),
        default_branch,
    }))
}

async fn test_connection(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<Json<crate::api::scm::ScmProbeResponse>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    let project = project_access(&store, &user, &name, Permission::Manage).await?;
    require_write(&headers)?;
    if project.scm_type == sisyphus_persistence::projects::repository::ScmType::None {
        return Ok(Json(crate::api::scm::ScmProbeResponse { head: None }));
    }
    let row = store.get_scm_credential(project.id).await?;
    let key = ensure_master_key(&runtime.config.master_key_path)
        .map_err(|e| ApiError::internal("master key", &e))?;
    let cred = crate::scm::resolve_plain_cred(row, &key)
        .map_err(|e| ApiError::internal("scm credential decrypt", &e))?;
    let head = match project.scm_type {
        sisyphus_persistence::projects::repository::ScmType::Git => crate::scm::git_ls_remote_head(
            &project.scm_url,
            cred.as_ref(),
            &crate::scm::ScmBins::default(),
        )
        .await
        .map(|(sha, _)| sha)
        .map_err(scm_probe_error)?,
        sisyphus_persistence::projects::repository::ScmType::Svn => crate::scm::svn_info_revision(
            &project.scm_url,
            cred.as_ref(),
            &crate::scm::ScmBins::default(),
        )
        .await
        .map_err(scm_probe_error)?,
        sisyphus_persistence::projects::repository::ScmType::None => None,
    };
    Ok(Json(crate::api::scm::ScmProbeResponse { head }))
}

fn scm_cred(username: Option<&str>, password: Option<&str>) -> Option<crate::scm::PlainScmCred> {
    match (username.unwrap_or_default(), password.unwrap_or_default()) {
        ("", "") => None,
        (username, password) => Some(crate::scm::PlainScmCred::new(
            username.to_owned(),
            password.to_owned(),
        )),
    }
}

fn validate_scm_url(url: &str) -> Result<(), ApiError> {
    if url.trim().is_empty() {
        return Err(ApiError::validation(
            "SCM 探测输入校验失败",
            vec![crate::api::error::ValidationIssue {
                path: "scm_url".into(),
                message: "仓库 URL 不能为空".into(),
            }],
        ));
    }
    Ok(())
}

fn scm_probe_error(error: crate::scm::ProbeError) -> ApiError {
    match error {
        crate::scm::ProbeError::MissingBinary(message) => ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "SCM_BINARY_MISSING",
            message,
            None,
        ),
        other => ApiError::validation(other.message(), vec![]),
    }
}

fn smtp_response(row: sisyphus_persistence::smtp_config::SmtpConfigRow) -> SmtpConfigResponse {
    SmtpConfigResponse {
        host: row.host,
        port: row.port,
        username: row.username,
        tls: row.tls,
        from_address: row.from_address,
        password_set: row.password_ciphertext.is_some(),
    }
}

async fn get_smtp(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
) -> Result<Json<SmtpConfigState>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    require_global_admin(&user)?;
    let config = store.get_smtp_config().await?.map(smtp_response);
    Ok(Json(SmtpConfigState {
        configured: config.is_some(),
        config,
    }))
}

async fn put_smtp(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<SmtpConfigState>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    require_global_admin(&user)?;
    require_write(&headers)?;
    let req: SmtpConfigRequest = parse_body(&body)?;
    crate::api::smtp_config::validate(&req)?;
    let existing = store.get_smtp_config().await?;
    let changed = req.password.is_some();
    let ciphertext = match req.password.as_deref() {
        Some(password) if !password.is_empty() => {
            let key = ensure_master_key(&runtime.config.master_key_path)
                .map_err(|e| ApiError::internal("master key", &e))?;
            Some(
                crate::security::encrypt(&key, password.as_bytes())
                    .map_err(|e| ApiError::internal("smtp password encrypt", &e))?,
            )
        }
        Some(_) => None,
        None => existing.and_then(|row| row.password_ciphertext),
    };
    store
        .set_smtp_config(
            &req.host,
            req.port,
            req.username.as_deref(),
            ciphertext.as_deref(),
            req.tls,
            &req.from_address,
            &user.username,
            now_ms(),
        )
        .await?;
    identity(&store).audit(now_ms(), &user.username, "smtp_config_changed", None,
        Some(&json!({"host":req.host,"port":req.port,"tls":req.tls.as_str(),"from_address":req.from_address,"password_changed":changed}).to_string())).await?;
    Ok(Json(SmtpConfigState {
        configured: true,
        config: Some(SmtpConfigResponse {
            host: req.host,
            port: req.port,
            username: req.username,
            tls: req.tls,
            from_address: req.from_address,
            password_set: ciphertext.is_some(),
        }),
    }))
}

async fn list_audit(
    State(runtime): State<Runtime>,
    headers: HeaderMap,
    Query(params): Query<crate::api::audit::AuditParams>,
) -> Result<Json<Vec<crate::api::audit::AuditEntryResponse>>, ApiError> {
    let (user, store) = context(&runtime, &headers).await?;
    require_global_admin(&user)?;
    let filter = crate::api::audit::parse_filter(&params)?;
    let (limit, offset) = crate::api::audit::parse_paging(&params)?;
    let rows = identity(&store).query_audit(&filter, limit, offset).await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let detail = row
            .detail
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|e| ApiError::internal("audit detail parse", &e))?;
        out.push(crate::api::audit::AuditEntryResponse {
            id: row.id,
            ts: row.ts,
            actor: row.actor,
            event: row.event,
            project: row.project_name,
            detail,
        });
    }
    Ok(Json(out))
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
        && project.scm_type == sisyphus_persistence::projects::repository::ScmType::None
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

use sisyphus_persistence::artifacts::postgres_deletions::DeletionJob;
