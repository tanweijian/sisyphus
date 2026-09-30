//! PostgreSQL legacy PAT routes and narrow context helpers for unmigrated adapters.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get},
};
use sisyphus_model::role::Permission;
use sisyphus_store::postgres::ManagementStore;
use sisyphus_store::security::postgres_identity::PostgresIdentity;
use sisyphus_store::{projects::repository::Project, security::users::User};

use super::{Runtime, authenticated};
use crate::api::auth::{AuthChannel, AuthContext};
use crate::api::csrf;
use crate::api::error::ApiError;
use crate::api::error::parse_body;

pub(super) fn router() -> Router<Runtime> {
    Router::new()
        .route("/auth/tokens", get(list_tokens).post(create_token))
        .route("/auth/tokens/{id}", delete(revoke_token))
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
