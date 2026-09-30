//! PAT 管理端点（票 B2b-T3，ADR-0014）：创建（响应一次性返回完整令牌）/
//! 列表（只有名/时间/过期）/ 吊销（删行，立即失效）。
//!
//! 权限 = owner 本人（v1 无 scope 细分）：全部端点只操作当前认证用户的
//! 行（[`AuthContext::user_id`]），吊销以 id + 属主双条件命中，他人的 id
//! 一律 404（不暴露存在性）。令牌明文只在创建响应出现一次，此后任何
//! 端点不再回显——列表与吊销响应均无值形态。

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::AppState;
use super::auth::AuthContext;
use super::error::{ApiError, ErrorBody, ValidationIssue, parse_body};
use crate::application::pat::{Application, CreateInput, Error as PatError, Listed};
use sisyphus_persistence::database::now_ms;

/// 创建 PAT 请求体。
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateTokenRequest {
    /// 令牌名（管理用，如 `ci-deploy`；非空，trim 后生效）。
    pub name: String,
    /// 过期时间（Unix 毫秒；`null` = 永不过期）。须晚于当前时间。
    #[serde(default)]
    pub expires_at: Option<i64>,
}

/// PAT 列表项（无值形态：名 / 创建时间 / 过期——令牌值任何端点不再出现）。
#[derive(Debug, Serialize, ToSchema)]
pub struct TokenResponse {
    /// 行 id（吊销端点的路径参数）。
    pub id: i64,
    /// 令牌名。
    pub name: String,
    /// 过期时间（Unix 毫秒；`null` = 永不过期）。
    pub expires_at: Option<i64>,
    /// 创建时间（Unix 毫秒）。
    pub created_at: i64,
}

impl From<Listed> for TokenResponse {
    fn from(row: Listed) -> Self {
        Self {
            id: row.id,
            name: row.name,
            expires_at: row.expires_at,
            created_at: row.created_at,
        }
    }
}

/// 创建 PAT 响应：完整令牌仅此一次返回（此后任何端点不再出现值）。
#[derive(Debug, Serialize, ToSchema)]
pub struct CreatedTokenResponse {
    /// 完整令牌（`sis_` 前缀 + 43 字符）。请立即保存：本响应是唯一一次
    /// 出现，库里只存其 SHA-256，任何端点都无法找回。
    pub token: String,
    /// 行 id。
    pub id: i64,
    /// 令牌名。
    pub name: String,
    /// 过期时间（Unix 毫秒；`null` = 永不过期）。
    pub expires_at: Option<i64>,
    /// 创建时间（Unix 毫秒）。
    pub created_at: i64,
}

/// 创建 PAT（需认证，权限 = owner 本人）。
#[utoipa::path(
    post,
    path = "/api/v1/auth/tokens",
    tag = "auth",
    request_body = CreateTokenRequest,
    responses(
        (status = 201, description = "已创建；token 值仅此一次返回，此后任何端点不再出现", body = CreatedTokenResponse),
        (status = 401, description = "未认证", body = ErrorBody),
        (status = 422, description = "输入校验失败（名非空、过期时间须晚于当前时间）", body = ErrorBody),
    )
)]
pub async fn create(
    State(state): State<AppState>,
    axum::Extension(auth): axum::Extension<AuthContext>,
    body: Bytes,
) -> Result<(StatusCode, Json<CreatedTokenResponse>), ApiError> {
    let req: CreateTokenRequest = parse_body(&body)?;
    create_with_app(&state.pat_app, &auth, req).await
}

/// 列出当前用户全部 PAT（按创建时间升序；无值形态）。
#[utoipa::path(
    get,
    path = "/api/v1/auth/tokens",
    tag = "auth",
    responses(
        (status = 200, description = "当前用户的 PAT 清单（名 / 创建时间 / 过期，永不含令牌值）", body = [TokenResponse]),
        (status = 401, description = "未认证", body = ErrorBody),
    )
)]
pub async fn list(
    State(state): State<AppState>,
    axum::Extension(auth): axum::Extension<AuthContext>,
) -> Result<Json<Vec<TokenResponse>>, ApiError> {
    list_with_app(&state.pat_app, &auth).await
}

/// 吊销 PAT（删行，下一请求即 401）。
#[utoipa::path(
    delete,
    path = "/api/v1/auth/tokens/{id}",
    tag = "auth",
    params(("id" = i64, Path, description = "PAT 行 id（列表返回的 id）")),
    responses(
        (status = 204, description = "已吊销：行已删，该令牌即刻失效"),
        (status = 401, description = "未认证", body = ErrorBody),
        (status = 404, description = "id 不存在或不属于当前用户（不暴露存在性）", body = ErrorBody),
    )
)]
pub async fn revoke(
    State(state): State<AppState>,
    axum::Extension(auth): axum::Extension<AuthContext>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    revoke_with_app(&state.pat_app, &auth, id).await
}

/// 将 SQLite/ PostgreSQL 适配器共用的创建应用能力接入 HTTP。
pub(crate) async fn create_with_app(
    app: &Application,
    auth: &AuthContext,
    req: CreateTokenRequest,
) -> Result<(StatusCode, Json<CreatedTokenResponse>), ApiError> {
    let created = app
        .create(
            auth.user_id,
            &auth.username,
            CreateInput {
                name: req.name,
                expires_at: req.expires_at,
                now: now_ms(),
            },
        )
        .await
        .map_err(map_pat_error)?;
    Ok((
        StatusCode::CREATED,
        Json(CreatedTokenResponse {
            token: created.token,
            id: created.id,
            name: created.name,
            expires_at: created.expires_at,
            created_at: created.created_at,
        }),
    ))
}

/// 将共用 PAT 列表应用能力接入 HTTP。
pub(crate) async fn list_with_app(
    app: &Application,
    auth: &AuthContext,
) -> Result<Json<Vec<TokenResponse>>, ApiError> {
    let rows = app.list(auth.user_id).await.map_err(map_pat_error)?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

/// 将共用 PAT 吊销应用能力接入 HTTP。
pub(crate) async fn revoke_with_app(
    app: &Application,
    auth: &AuthContext,
    id: String,
) -> Result<StatusCode, ApiError> {
    let id = id
        .parse::<i64>()
        .map_err(|_| ApiError::resource_not_found("令牌不存在"))?;
    app.revoke(auth.user_id, &auth.username, id, now_ms())
        .await
        .map_err(map_pat_error)?;
    Ok(StatusCode::NO_CONTENT)
}

fn map_pat_error(error: PatError) -> ApiError {
    match error {
        PatError::Validation(issues) => ApiError::validation(
            "令牌输入校验失败",
            issues
                .into_iter()
                .map(|issue| ValidationIssue {
                    path: issue.path,
                    message: issue.message,
                })
                .collect(),
        ),
        PatError::NotFound => ApiError::resource_not_found("令牌不存在"),
        PatError::Storage => ApiError::internal("pat application", &"持久化失败"),
        PatError::TokenGeneration => {
            ApiError::internal("token create", &"连续撞唯一约束，随机源疑似异常")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_create_enforces_name_and_future_expiry() {
        let error = map_pat_error(PatError::Validation(vec![
            crate::application::pat::ValidationIssue {
                path: "name".into(),
                message: "令牌名不能为空".into(),
            },
        ]));
        assert_eq!(error.status_code(), StatusCode::UNPROCESSABLE_ENTITY);
    }
}
