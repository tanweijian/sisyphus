//! 认证端点与中间件（票 B2b-T1/T2/T3/T4，ADR-0014）：Setup Token /
//! register / login / logout / me / 自助改密，挂在 `/api/v1` 受保护段全局面
//! 的认证中间件（cookie 会话 + Bearer PAT 双通道，T3），以及 login 上的
//! 进程内限流（per-IP + per-username）。
//!
//! - 认证（401）是全局 middleware，两通道同权重放：cookie 里的 session id
//!   → SHA-256 查行 → 未过期 → 用户未禁用，通过即顺延（remember_me 30 天 /
//!   缺省 7 天滑动过期，票 #114）；
//!   或 `Authorization: Bearer sis_…`（PAT，T3）→ 哈希查行 → 未过期 →
//!   用户未禁用。携 Bearer scheme 的 Authorization 头按显式凭据对待
//!   （优先于 cookie，与 CSRF 中间件的「Bearer 免疫」同一模型）；失败/
//!   缺失一律 401 统一 JSON 形态。通过即把 [`AuthContext`]（含认证通道）
//!   注入请求扩展。
//! - 放行面即路由结构（[`super::router`]）：login、register 与 Setup 挂公开
//!   段不经用户认证中间件；Setup 各端点自行检查初始化状态与短时授权。
//! - cookie：HttpOnly + SameSite=Lax + Path=/，v1 不设 Secure（跨公网走 TLS
//!   的立场随部署文档，ADR-0014）。CSRF 面在 [`super::csrf`]（B2b-T2）；
//!   授权（403 extractor）在 [`super::policy`]。PAT 管理端点在
//!   [`super::tokens`]；用户管理（全局 admin）在 [`super::users`]（T4）。

use axum::Json;
use axum::body::Bytes;
use axum::extract::ConnectInfo;
use axum::extract::Request;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::http::header;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde::Serialize;
use std::net::SocketAddr;
use utoipa::ToSchema;

use super::AppState;
use super::error::{ApiError, ErrorBody, ValidationIssue, parse_body};
use crate::auth::{
    MIN_PASSWORD_LEN, REMEMBER_ME_MAX_AGE_SECS, SESSION_COOKIE_NAME, TokenFamily,
    generate_session_id, hash_password, session_id_hash, session_ttl_ms, token_family, token_hash,
    verify_password,
};
use crate::setup_access::{COOKIE_NAME as SETUP_COOKIE_NAME, TTL_SECS, VerifyResult};
use sisyphus_persistence::database::StoreError;
use sisyphus_persistence::database::now_ms;

/// session id 撞主键的换号重试次数（32 字节随机碰撞，概率上不可达）。
const SESSION_ID_ATTEMPTS: usize = 3;

/// 认证通过的请求上下文（中间件注入请求扩展，handler 经 `Extension` 取）。
#[derive(Debug, Clone)]
pub struct AuthContext {
    /// 用户 id。
    pub user_id: i64,
    /// 用户名。
    pub username: String,
    /// 全局管理员。
    pub is_admin: bool,
    /// 认证通道（会话面动作按通道分岔：登出删行、滑动续发 cookie 只对
    /// cookie 会话有意义；Bearer PAT 无会话行）。
    pub channel: AuthChannel,
}

/// 认证通道（[`AuthContext`] 携带）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthChannel {
    /// cookie 会话：认证动作的落点见 `id_hash` 字段。
    Session {
        /// session id 的 SHA-256（登出删行、认证响应续发同值 cookie 刷新
        /// Max-Age 的落点）。
        id_hash: String,
    },
    /// Bearer PAT：无会话行——登出无事可做（PAT 吊销走 DELETE
    /// /auth/tokens/{id}），响应不续发 cookie。
    Pat,
}

/// 首位管理员完成操作与普通登录共用的凭据请求体。
#[derive(Debug, Deserialize, ToSchema)]
pub struct CredentialsRequest {
    /// 用户名。
    pub username: String,
    /// 密码（最小长度 8，无复杂度规则）。
    pub password: String,
    /// 保持登录（票 #114）：`true` → 会话 cookie 带 30 天 Max-Age（持久，关浏览器
    /// 再开仍登录）+ 服务端 30 天滑动；缺省/`false` → 会话级 cookie（无 Max-Age，
    /// 关浏览器即失效）+ 服务端 7 天滑动。setup 不建会话，本字段对其无意义（忽略）。
    #[serde(default)]
    pub remember_me: bool,
}

/// First-run settings are separate from the ordinary login/register contract.
#[derive(Deserialize, ToSchema)]
pub struct SetupCompleteRequest {
    /// First Super Administrator name.
    pub username: String,
    /// First Super Administrator password.
    pub password: String,
    /// Relational backend selection on a fresh installation.
    #[serde(default)]
    pub database_backend: Option<String>,
    /// PostgreSQL connection fields supplied through Setup.
    #[serde(default)]
    pub postgres: Option<SetupPostgresRequest>,
    #[serde(default)]
    /// Local artifact retention in days, when editable.
    pub retention_days: Option<i64>,
    #[serde(default)]
    /// Archived log retention in days, when editable.
    pub log_retention_days: Option<i64>,
    #[serde(default)]
    /// Shared destination for new build artifacts and log archives.
    pub build_data_backend: Option<String>,
    #[serde(default)]
    /// Optional S3 field updates.
    pub s3: Option<SetupS3Request>,
}

/// PostgreSQL fields; unchanged secret values may be omitted.
#[derive(Default, Deserialize, ToSchema)]
pub struct SetupPostgresRequest {
    /// PostgreSQL host.
    pub host: Option<String>,
    /// PostgreSQL port.
    pub port: Option<u16>,
    /// Pre-created database.
    pub database: Option<String>,
    /// Dedicated application account.
    pub username: Option<String>,
    /// Account password.
    pub password: Option<String>,
    /// `verify-full` or `disable`.
    pub tls: Option<String>,
    /// Optional trusted CA path.
    pub ca_path: Option<String>,
}

/// Only supplied fields are persisted. Clients omit unchanged credentials.
#[derive(Default, Deserialize, ToSchema)]
pub struct SetupS3Request {
    /// S3-compatible endpoint.
    pub endpoint: Option<String>,
    /// Signing region.
    pub region: Option<String>,
    /// Bucket name.
    pub bucket: Option<String>,
    /// Optional root prefix.
    pub prefix: Option<String>,
    /// Write-only access key ID.
    pub access_key_id: Option<String>,
    /// Write-only secret key.
    pub secret_access_key: Option<String>,
    /// Path-style addressing switch.
    pub path_style: Option<bool>,
    /// Optional local CA certificate path.
    pub ca_path: Option<String>,
}

/// 当前用户视图（setup / login / me 共用；SPA 引导用）。
#[derive(Debug, Serialize, ToSchema)]
pub struct MeResponse {
    /// 用户名。
    pub username: String,
    /// 是否全局管理员。
    pub is_admin: bool,
}

/// Public, read-only setup state. No user or instance details are exposed.
#[derive(Debug, Serialize, ToSchema)]
pub struct SetupStatusResponse {
    /// Whether the first administrator still needs to be created.
    pub setup_needed: bool,
}

/// Return the public, read-only setup state.
#[utoipa::path(
    get,
    path = "/api/v1/auth/setup-status",
    tag = "auth",
    responses((status = 200, description = "是否需要初始化引导", body = SetupStatusResponse))
)]
pub async fn setup_status(
    State(state): State<AppState>,
) -> Result<Json<SetupStatusResponse>, ApiError> {
    Ok(Json(SetupStatusResponse {
        setup_needed: state.setup.setup_needed().await?,
    }))
}

/// Deployment token supplied in the request body, never in a URL.
#[derive(Debug, Deserialize, ToSchema)]
pub struct SetupVerifyRequest {
    /// Token copied from this server run's dedicated startup output.
    pub token: String,
}

/// Exchange the deployment token for a short-lived Setup-only cookie.
#[utoipa::path(
    post,
    path = "/api/v1/auth/setup/verify",
    tag = "auth",
    request_body = SetupVerifyRequest,
    responses(
        (status = 204, description = "Token 有效，设置短时 HttpOnly Setup cookie"),
        (status = 401, description = "Token 无效或已过期", body = ErrorBody),
        (status = 429, description = "验证尝试过多", body = ErrorBody),
    )
)]
pub async fn setup_verify(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !state.setup.setup_needed().await? {
        return Err(ApiError::not_found());
    }
    require_setup_origin(&headers)?;
    let req: SetupVerifyRequest = parse_body(&body)?;
    let access = state
        .setup_access
        .as_ref()
        .ok_or_else(ApiError::not_found)?;
    match access.verify(&req.token, addr.ip(), now_ms()) {
        VerifyResult::Granted(grant) => {
            let mut response = StatusCode::NO_CONTENT.into_response();
            response.headers_mut().insert(
                header::SET_COOKIE,
                format!("{SETUP_COOKIE_NAME}={grant}; HttpOnly; SameSite=Strict; Path=/api/v1/auth/setup; Max-Age={TTL_SECS}")
                    .parse()
                    .expect("setup cookie header"),
            );
            Ok(response)
        }
        VerifyResult::Invalid => Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "SETUP_TOKEN_INVALID",
            "Setup Token 无效或已过期，请使用本次启动输出中的 Token",
            None,
        )),
        VerifyResult::Limited(retry_ms) => {
            let mut response = ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "RATE_LIMITED",
                "Setup Token 验证尝试过于频繁，请稍后再试",
                Some(serde_json::json!({ "retry_after_ms": retry_ms })),
            )
            .into_response();
            response.headers_mut().insert(
                header::RETRY_AFTER,
                ((retry_ms + 999) / 1000)
                    .to_string()
                    .parse()
                    .expect("retry header"),
            );
            Ok(response)
        }
    }
}

fn require_setup_origin(headers: &HeaderMap) -> Result<(), ApiError> {
    if super::csrf::setup_write_allowed(headers) {
        Ok(())
    } else {
        Err(ApiError::csrf_rejected())
    }
}

async fn require_setup_grant(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    if !state.setup.setup_needed().await? {
        return Err(ApiError::not_found());
    }
    let grant = cookie_value(headers, SETUP_COOKIE_NAME).unwrap_or_default();
    if !state
        .setup_access
        .as_ref()
        .is_some_and(|access| access.authorized(&grant, now_ms()))
    {
        return Err(ApiError::unauthorized());
    }
    Ok(())
}

/// Read the effective startup data directory under Setup authorization.
#[utoipa::path(
    get,
    path = "/api/v1/auth/setup/config",
    tag = "auth",
    responses((status = 200, description = "需要 Setup 授权的配置视图", body = SetupConfigResponse),
        (status = 401, description = "Setup 授权缺失或过期", body = ErrorBody))
)]
pub async fn setup_config(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<SetupConfigResponse>, ApiError> {
    require_setup_grant(&state, &headers).await?;
    let file = read_setup_file(&state)?;
    let file_s3 = file.storage.s3.as_ref();
    let config = &state.setup_config_snapshot;
    let env = &config.setup_env;
    let s3 = config.s3.as_ref();
    Ok(Json(SetupConfigResponse {
        data_dir: SetupPathResponse::new(&state.data_dir, state.setup_data_dir_source),
        local_artifacts: SetupPathResponse::new(
            &state.data_dir.join(crate::config::ARTIFACTS_DIR),
            state.setup_data_dir_source,
        ),
        master_key_path: SetupPathResponse::new(
            &state.setup_master_key_path,
            state.setup_master_key_source,
        ),
        retention_days: SetupRetentionResponse::new(
            state.setup_retention_days,
            state.setup_retention_days_source,
        ),
        log_retention_days: SetupRetentionResponse::new(
            state.setup_log_retention_days,
            state.setup_log_retention_days_source,
        ),
        build_data_backend: SetupTextResponse::new(
            match config.build_data_backend {
                crate::config::LogArchiveBackend::Local => "local".into(),
                crate::config::LogArchiveBackend::S3 => "s3".into(),
            },
            setup_source(
                config.setup_cli.build_data_backend.is_some()
                    || config.setup_cli.log_archive_backend.is_some(),
                env.build_data_backend.is_some() || env.log_archive_backend.is_some(),
                file.storage.build_data_backend.is_some()
                    || file.storage.log_archive_backend.is_some(),
            ),
        ),
        s3: SetupS3Response {
            configured: s3.is_some(),
            endpoint: SetupTextResponse::new(
                s3.map(|s| s.endpoint.clone()).unwrap_or_default(),
                setup_source(
                    config.setup_cli.s3_endpoint.is_some(),
                    env.s3_endpoint.is_some(),
                    file_s3.and_then(|s| s.endpoint.as_ref()).is_some(),
                ),
            ),
            region: SetupTextResponse::new(
                s3.map(|s| s.region.clone()).unwrap_or_default(),
                setup_source(
                    config.setup_cli.s3_region.is_some(),
                    env.s3_region.is_some(),
                    file_s3.and_then(|s| s.region.as_ref()).is_some(),
                ),
            ),
            bucket: SetupTextResponse::new(
                s3.map(|s| s.bucket.clone()).unwrap_or_default(),
                setup_source(
                    config.setup_cli.s3_bucket.is_some(),
                    env.s3_bucket.is_some(),
                    file_s3.and_then(|s| s.bucket.as_ref()).is_some(),
                ),
            ),
            prefix: SetupTextResponse::new(
                s3.map(|s| s.prefix.clone()).unwrap_or_default(),
                setup_source(
                    config.setup_cli.s3_prefix.is_some(),
                    env.s3_prefix.is_some(),
                    file_s3.and_then(|s| s.prefix.as_ref()).is_some(),
                ),
            ),
            path_style: SetupBoolResponse::new(
                s3.map(|s| s.path_style).unwrap_or(true),
                setup_source(
                    config.setup_cli.s3_path_style.is_some(),
                    env.s3_path_style.is_some(),
                    file_s3.and_then(|s| s.path_style).is_some(),
                ),
            ),
            ca_path: SetupTextResponse::new(
                s3.and_then(|s| s.ca_path.as_ref())
                    .map(|p| p.display().to_string())
                    .unwrap_or_default(),
                setup_source(
                    config.setup_cli.s3_ca_path.is_some(),
                    env.s3_ca_path.is_some(),
                    file_s3.and_then(|s| s.ca_path.as_ref()).is_some(),
                ),
            ),
            access_key_id: SetupSecretResponse::new(
                s3.is_some(),
                setup_source(
                    config.setup_cli.s3_access_key_id.is_some(),
                    env.s3_access_key_id.is_some(),
                    file_s3.and_then(|s| s.access_key_id.as_ref()).is_some(),
                ),
            ),
            secret_access_key: SetupSecretResponse::new(
                s3.is_some(),
                setup_source(
                    config.setup_cli.s3_secret_access_key.is_some(),
                    env.s3_secret_access_key.is_some(),
                    file_s3.and_then(|s| s.secret_access_key.as_ref()).is_some(),
                ),
            ),
        },
        restart_required: true,
    }))
}

fn read_setup_file(state: &AppState) -> Result<crate::config::FileConfig, ApiError> {
    let text = match std::fs::read_to_string(state.data_dir.join(crate::config::CONFIG_FILE_NAME)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(crate::config::FileConfig::default());
        }
        Err(error) => return Err(ApiError::internal("read setup config", &error)),
    };
    crate::config::parse_toml(&text)
        .map_err(|_| ApiError::validation("当前配置文件无法解析", vec![]))
}

fn setup_source(cli: bool, env: bool, file: bool) -> crate::config::ConfigSource {
    use crate::config::ConfigSource;
    if cli {
        ConfigSource::Cli
    } else if env {
        ConfigSource::Environment
    } else if file {
        ConfigSource::File
    } else {
        ConfigSource::Default
    }
}

/// Active startup paths; all are display-only until Server restart.
#[derive(Debug, Serialize, ToSchema)]
pub struct SetupConfigResponse {
    /// Directory containing the database and local instance files.
    pub data_dir: SetupPathResponse,
    /// Local artifact directory, including artifacts created before S3 use.
    pub local_artifacts: SetupPathResponse,
    /// Path of the active master-key file; never its contents.
    pub master_key_path: SetupPathResponse,
    /// Effective local-artifact retention (S3 artifacts remain permanent).
    pub retention_days: SetupRetentionResponse,
    /// Effective log-archive retention.
    pub log_retention_days: SetupRetentionResponse,
    /// Effective shared destination for new build artifacts and log archives.
    pub build_data_backend: SetupTextResponse,
    /// Effective S3 fields; credentials are represented only by presence.
    pub s3: SetupS3Response,
    /// Whether a successful change will require a Server restart.
    pub restart_required: bool,
}

/// Nonsecret effective text with provenance and editability.
#[derive(Debug, Serialize, ToSchema)]
pub struct SetupTextResponse {
    /// Effective startup value.
    pub value: String,
    /// Configuration source.
    pub source: String,
    /// Whether Setup may persist a replacement.
    pub editable: bool,
}

impl SetupTextResponse {
    fn new(value: String, source: crate::config::ConfigSource) -> Self {
        Self {
            value,
            source: source.as_str().into(),
            editable: matches!(
                source,
                crate::config::ConfigSource::File | crate::config::ConfigSource::Default
            ),
        }
    }
}

/// Effective boolean setting with provenance and editability.
#[derive(Debug, Serialize, ToSchema)]
pub struct SetupBoolResponse {
    /// Effective startup value.
    pub value: bool,
    /// Configuration source.
    pub source: String,
    /// Whether Setup may persist a replacement.
    pub editable: bool,
}

impl SetupBoolResponse {
    fn new(value: bool, source: crate::config::ConfigSource) -> Self {
        Self {
            value,
            source: source.as_str().into(),
            editable: matches!(
                source,
                crate::config::ConfigSource::File | crate::config::ConfigSource::Default
            ),
        }
    }
}

/// Secret presence only; the value is never serialized.
#[derive(Debug, Serialize, ToSchema)]
pub struct SetupSecretResponse {
    /// Whether the startup configuration contains this credential.
    pub configured: bool,
    /// Configuration source.
    pub source: String,
    /// Whether Setup may persist a replacement.
    pub editable: bool,
}

impl SetupSecretResponse {
    fn new(configured: bool, source: crate::config::ConfigSource) -> Self {
        Self {
            configured,
            source: source.as_str().into(),
            editable: matches!(
                source,
                crate::config::ConfigSource::File | crate::config::ConfigSource::Default
            ),
        }
    }
}

/// Effective S3 settings available to an authorized deployer.
#[derive(Debug, Serialize, ToSchema)]
pub struct SetupS3Response {
    /// Whether the startup process has a complete S3 backend.
    pub configured: bool,
    /// Endpoint.
    pub endpoint: SetupTextResponse,
    /// Signing region.
    pub region: SetupTextResponse,
    /// Bucket.
    pub bucket: SetupTextResponse,
    /// Root prefix.
    pub prefix: SetupTextResponse,
    /// Path-style switch.
    pub path_style: SetupBoolResponse,
    /// Optional CA certificate path.
    pub ca_path: SetupTextResponse,
    /// Access key presence.
    pub access_key_id: SetupSecretResponse,
    /// Secret key presence.
    pub secret_access_key: SetupSecretResponse,
}

/// A nonsecret effective startup path with provenance and editability.
#[derive(Debug, Serialize, ToSchema)]
pub struct SetupPathResponse {
    /// Path used by this Server run.
    pub value: String,
    /// One of cli, environment, config_file, or default.
    pub source: String,
    /// Startup paths cannot be changed through Setup.
    pub editable: bool,
}

impl SetupPathResponse {
    fn new(path: &std::path::Path, source: crate::config::ConfigSource) -> Self {
        Self {
            value: path.display().to_string(),
            source: source.as_str().to_string(),
            editable: false,
        }
    }
}

/// A retention setting with provenance and editability. The value is the
/// setting active for this Server run; a submitted change takes effect after
/// restart and is never presented as active before then.
#[derive(Debug, Serialize, ToSchema)]
pub struct SetupRetentionResponse {
    /// Value active for this Server run.
    pub value: i64,
    /// Startup provenance.
    pub source: String,
    /// Whether Setup may persist an override.
    pub editable: bool,
    /// Whether the persisted value waits for restart.
    pub restart_required: bool,
}

impl SetupRetentionResponse {
    fn new(value: i64, source: crate::config::ConfigSource) -> Self {
        Self {
            value,
            source: source.as_str().to_string(),
            editable: matches!(
                source,
                crate::config::ConfigSource::File | crate::config::ConfigSource::Default
            ),
            restart_required: true,
        }
    }
}

/// Create the first Super Administrator and finish Setup atomically.
#[utoipa::path(
    post,
    path = "/api/v1/auth/setup/complete",
    tag = "auth",
    request_body = SetupCompleteRequest,
    responses(
        (status = 201, description = "首个超级管理员已创建并完成初始化", body = SetupCompleteResponse),
        (status = 401, description = "Setup 授权缺失或过期", body = ErrorBody),
        (status = 404, description = "初始化已完成", body = ErrorBody),
        (status = 422, description = "用户名或密码校验失败", body = ErrorBody),
    )
)]
pub async fn setup_complete(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    // Lock before checking the grant: once one request claims Setup, a queued
    // request must observe the completed state before it can persist config.
    let _completion_guard = state.setup_completion.lock().await;
    require_setup_grant(&state, &headers).await?;
    require_setup_origin(&headers)?;
    let req: SetupCompleteRequest = parse_body(&body)?;
    if req
        .database_backend
        .as_deref()
        .is_some_and(|backend| backend != "sqlite")
        || req.postgres.is_some()
    {
        return Err(ApiError::validation(
            "已有 SQLite 安装不能通过 Setup 切换数据库后端",
            vec![],
        ));
    }
    validate_new_account(&req.username, &req.password)?;
    validate_setup_retention(&state, &req)?;
    let s3_patch = validate_setup_storage(&state, &req).await?;

    let storage_changed = req.retention_days.is_some()
        || req.log_retention_days.is_some()
        || req.build_data_backend.is_some()
        || s3_patch.is_some();
    if storage_changed {
        crate::config::persist_setup_settings(
            &state.data_dir.join(crate::config::CONFIG_FILE_NAME),
            req.retention_days,
            req.log_retention_days,
            req.build_data_backend.as_deref(),
            s3_patch.as_ref(),
        )
        .map_err(|error| ApiError::internal("persist setup storage", &error))?;
    }

    let hash = hash_password(&req.password).await;
    let user = state
        .setup
        .create_first_admin(req.username.trim(), &hash)
        .await?
        .ok_or_else(ApiError::not_found)?;
    if let Some(access) = state.setup_access.as_ref() {
        access.invalidate();
    }
    let mut response = (
        StatusCode::CREATED,
        Json(SetupCompleteResponse {
            username: user.username,
            is_admin: user.is_admin,
            restart_required: storage_changed,
        }),
    )
        .into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        format!(
            "{SETUP_COOKIE_NAME}=; HttpOnly; SameSite=Strict; Path=/api/v1/auth/setup; Max-Age=0"
        )
        .parse()
        .expect("setup cookie clear"),
    );
    Ok(response)
}

fn validate_setup_retention(state: &AppState, req: &SetupCompleteRequest) -> Result<(), ApiError> {
    let mut issues = Vec::new();
    for (path, value, source) in [
        (
            "retention_days",
            req.retention_days,
            state.setup_retention_days_source,
        ),
        (
            "log_retention_days",
            req.log_retention_days,
            state.setup_log_retention_days_source,
        ),
    ] {
        if let Some(days) = value {
            if days < 1 {
                issues.push(ValidationIssue {
                    path: path.into(),
                    message: "保留期天数须为大于等于 1 的整数".into(),
                });
            }
            if !matches!(
                source,
                crate::config::ConfigSource::File | crate::config::ConfigSource::Default
            ) {
                issues.push(ValidationIssue {
                    path: path.into(),
                    message: "该值由命令行或环境变量控制，只读且不能由 Setup 覆盖".into(),
                });
            }
        }
    }
    if issues.is_empty() {
        Ok(())
    } else {
        Err(ApiError::validation("保留期设置校验失败", issues))
    }
}

async fn validate_setup_storage(
    state: &AppState,
    req: &SetupCompleteRequest,
) -> Result<Option<crate::config::S3File>, ApiError> {
    use crate::config::S3File;
    let startup = &state.setup_config_snapshot;
    let mut file = read_setup_file(state)?;
    let env = &startup.setup_env;
    let cli = &startup.setup_cli;
    let mut issues = Vec::new();
    if req.build_data_backend.is_some()
        && (cli.build_data_backend.is_some()
            || env.build_data_backend.is_some()
            || cli.log_archive_backend.is_some()
            || env.log_archive_backend.is_some())
    {
        issues.push(ValidationIssue {
            path: "build_data_backend".into(),
            message: "该值由命令行或环境变量控制，只读且不能由 Setup 覆盖".into(),
        });
    }
    if let Some(backend) = &req.build_data_backend {
        file.storage.build_data_backend = Some(backend.clone());
        file.storage.log_archive_backend = None;
    }
    let mut patch = None;
    if let Some(input) = &req.s3 {
        let mut submitted = S3File::default();
        let mut candidate = file.storage.s3.clone().unwrap_or_default();
        macro_rules! text_field {
            ($field:ident, $env:ident) => {
                if let Some(value) = &input.$field {
                    if cli.$env.is_some() || env.$env.is_some() {
                        issues.push(ValidationIssue { path: concat!("s3.", stringify!($field)).into(), message: "该值由命令行或环境变量控制，只读且不能由 Setup 覆盖".into() });
                    } else {
                        submitted.$field = Some(value.clone());
                        candidate.$field = Some(value.clone());
                    }
                }
            };
        }
        text_field!(endpoint, s3_endpoint);
        text_field!(region, s3_region);
        text_field!(bucket, s3_bucket);
        text_field!(prefix, s3_prefix);
        text_field!(access_key_id, s3_access_key_id);
        text_field!(secret_access_key, s3_secret_access_key);
        if let Some(value) = input.path_style {
            if cli.s3_path_style.is_some() || env.s3_path_style.is_some() {
                issues.push(ValidationIssue {
                    path: "s3.path_style".into(),
                    message: "该值由命令行或环境变量控制，只读且不能由 Setup 覆盖".into(),
                });
            } else {
                submitted.path_style = Some(value);
                candidate.path_style = Some(value);
            }
        }
        if let Some(value) = &input.ca_path {
            if cli.s3_ca_path.is_some() || env.s3_ca_path.is_some() {
                issues.push(ValidationIssue {
                    path: "s3.ca_path".into(),
                    message: "该值由命令行或环境变量控制，只读且不能由 Setup 覆盖".into(),
                });
            } else {
                submitted.ca_path = Some(value.into());
                candidate.ca_path = if value.trim().is_empty() {
                    None
                } else {
                    Some(value.into())
                };
            }
        }
        file.storage.s3 = Some(candidate);
        patch = Some(submitted);
    }
    if !issues.is_empty() {
        return Err(ApiError::validation("存储设置包含只读字段", issues));
    }
    let merged = crate::config::merge(state.data_dir.clone(), cli, env, &file)
        .map_err(|error| ApiError::validation(format!("存储配置校验失败：{error}"), vec![]))?;
    if req.s3.is_some() && merged.s3.is_none() {
        return Err(ApiError::validation("S3 必填字段未配置", vec![]));
    }
    if let Some(s3) = merged.s3.as_ref() {
        let client = sisyphus_persistence::object_store::S3Client::new(s3)
            .map_err(|_| ApiError::validation("S3 后端不可用，请检查配置和 CA 文件", vec![]))?;
        client.head_bucket().await.map_err(|_| {
            ApiError::validation("S3 后端不可用，请检查连接、凭据和 bucket", vec![])
        })?;
        let identity = sisyphus_persistence::object_store::S3BackendIdentity::from_config(s3);
        if state.persistence.s3_identity_conflicts(&identity).await? {
            return Err(ApiError::validation(
                "S3 后端身份与已有对象引用不一致",
                vec![],
            ));
        }
    }
    // The active state is unchanged until restart; only the submitted file fields are saved.
    Ok(patch)
}

/// Setup completion response makes the restart boundary explicit to API clients.
#[derive(Debug, Serialize, ToSchema)]
pub struct SetupCompleteResponse {
    /// Newly created administrator username.
    pub username: String,
    /// Whether the new user is a global administrator.
    pub is_admin: bool,
    /// Whether the submitted retention settings require restart.
    pub restart_required: bool,
}

/// 自注册（票 B2b-T4，ADR-0014）：注册开关（config `[auth]
/// registration_enabled`，默认关）打开时自建**非管理员**账号；关闭时一律
/// 403（内网由全局 admin 建号）。空库时同样 403——首个账号必须经 Token 验证
/// 后的 Setup 完成操作成为全局 admin，否则自注册出普通用户后 Setup 永久关闭、实例
/// 再无管理员入口。成功响应不带会话（与 setup 同形：登录是独立一步）。
#[utoipa::path(
    post,
    path = "/api/v1/auth/register",
    tag = "auth",
    request_body = CredentialsRequest,
    responses(
        (status = 201, description = "非管理员账号已创建（不带会话，登录是独立一步）", body = MeResponse),
        (status = 403, description = "注册开关未开启，或用户表为空（先完成 Setup）", body = ErrorBody),
        (status = 409, description = "用户名已存在", body = ErrorBody),
        (status = 422, description = "输入校验失败（用户名非空/字符集、密码最小 8 位）", body = ErrorBody),
    )
)]
pub async fn register(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<(StatusCode, Json<MeResponse>), ApiError> {
    // 开关判定先行（关时对任何输入一律 403，不借校验错误泄露开关状态）。
    if !state.registration_enabled {
        return Err(ApiError::forbidden("注册开关未开启：账号由全局管理员创建"));
    }
    if state.users.count().await? == 0 {
        return Err(ApiError::forbidden(
            "注册不可用：请先完成初始化引导（创建全局管理员）",
        ));
    }
    let req: CredentialsRequest = parse_body(&body)?;
    validate_new_account(&req.username, &req.password)?;

    let hash = hash_password(&req.password).await;
    let user = state
        .users
        .create(req.username.trim(), &hash, false)
        .await?;
    // 审计（票 B2b-T7）：自注册建号与全局 admin 建号同为 user_created
    // （detail 同形态：记目标用户名）。
    state
        .audit
        .insert(
            now_ms(),
            &user.username,
            sisyphus_persistence::security::audit::AuditEvent::UserCreated,
            None,
            Some(&serde_json::json!({ "username": user.username }).to_string()),
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(MeResponse {
            username: user.username,
            is_admin: user.is_admin,
        }),
    ))
}

/// 登录：用户名密码换取会话 cookie。
///
/// 登录限流（票 B2b-T2，ADR-0014）：per-IP（直连地址，v1 不信任
/// X-Forwarded-For，反代场景写进部署文档）与 per-username 双键独立计数，
/// 任一键冷却中即 429；失败对双键各记一次，成功对双键清零。
#[utoipa::path(
    post,
    path = "/api/v1/auth/login",
    tag = "auth",
    request_body = CredentialsRequest,
    responses(
        (status = 200, description = "登录成功，Set-Cookie 下发会话（HttpOnly + SameSite=Lax + Path=/；remember_me=true 带 30 天 Max-Age 持久 cookie，缺省/false 为会话级 cookie 无 Max-Age）", body = MeResponse),
        (status = 401, description = "用户名或密码错误（不区分两者）", body = ErrorBody),
        (status = 422, description = "请求体不是合法 JSON 或形态不符", body = ErrorBody),
        (status = 429, description = "登录尝试过于频繁（per-IP / per-username 连续 5 败进入冷却，随连续触发递增、封顶 15 分钟）", body = ErrorBody),
    )
)]
pub async fn login(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let req: CredentialsRequest = parse_body(&body)?;
    let ip = addr.ip().to_string();
    let username = req.username.trim().to_string();

    // 限流双键：直连 IP 与用户名（用户名 trim 后与查找同形）。任一冷却
    // 中即 429——正确密码也不放行（暴破拖慢是本面的唯一目标）。
    let now = now_ms();
    if let Some(retry_after_ms) = state.login_limiter.check_login(&ip, &username, now) {
        // 审计（票 B2b-T7）：限流触达也是失败认证——暴破被拖慢的轨迹要能
        // 从审计面看到（登录失败事件，actor 为被尝试的用户名）。
        record_login_failure(&state, &username, now).await?;
        return Ok(rate_limited(retry_after_ms));
    }

    let user = match state.users.get_by_username(&username).await? {
        Some(user) => user,
        None => {
            // 防用户枚举的时间侧信道：用户不存在时也跑一次真哈希校验，
            // 与「用户在、密码错」分支耗时一致（响应形态本就一致）。
            verify_password(&req.password, &dummy_hash().await).await;
            state
                .login_limiter
                .record_login_failure(&ip, &username, now);
            record_login_failure(&state, &username, now).await?;
            return Err(ApiError::unauthorized());
        }
    };
    if user.disabled || !verify_password(&req.password, &user.password_hash).await {
        state
            .login_limiter
            .record_login_failure(&ip, &username, now);
        record_login_failure(&state, &username, now).await?;
        return Err(ApiError::unauthorized());
    }
    state.login_limiter.record_login_success(&ip, &username);
    record_login_success(&state, &username, now).await?;

    // 会话形态由 remember_me 分岔（票 #114）：勾选 → 30 天滑动 + 持久 cookie；
    // 缺省 → 7 天滑动 + 会话级 cookie。形态落库（remember_me 列），中间件凭
    // session 行还原滑动 TTL 与续发 cookie，不读 cookie 属性。
    let remember_me = req.remember_me;
    let ttl_ms = session_ttl_ms(remember_me);

    // 建会话：撞主键（概率上不可达）换 id 重试。
    let mut session_id = None;
    for _ in 0..SESSION_ID_ATTEMPTS {
        let id = generate_session_id();
        match state
            .sessions
            .insert(
                &session_id_hash(&id),
                user.id,
                now,
                now + ttl_ms,
                remember_me,
            )
            .await
        {
            Ok(()) => {
                session_id = Some(id);
                break;
            }
            Err(StoreError::Unique(_)) => continue,
            Err(e) => return Err(e.into()),
        }
    }
    let Some(session_id) = session_id else {
        return Err(ApiError::internal(
            "session create",
            &"连续撞主键，随机源疑似异常",
        ));
    };

    let me = MeResponse {
        username: user.username,
        is_admin: user.is_admin,
    };
    let mut resp = (StatusCode::OK, Json(me)).into_response();
    set_session_cookie(&mut resp, &session_id, remember_me);
    Ok(resp)
}

/// 登出：删会话行（原 cookie 即刻失效）并清 cookie。
///
/// Bearer PAT 通道无会话可结束：204 无动作（PAT 的失效面是吊销端点，
/// [`super::tokens::revoke`]）。
#[utoipa::path(
    post,
    path = "/api/v1/auth/logout",
    tag = "auth",
    responses(
        (status = 204, description = "已登出：会话删除 + Set-Cookie 清空（需认证；Bearer PAT 通道无事可做，同 204）"),
        (status = 401, description = "未认证", body = ErrorBody),
    )
)]
pub async fn logout(
    State(state): State<AppState>,
    axum::Extension(auth): axum::Extension<AuthContext>,
) -> Result<Response, ApiError> {
    let mut resp = StatusCode::NO_CONTENT.into_response();
    if let AuthChannel::Session { id_hash } = &auth.channel {
        state.sessions.delete(id_hash).await?;
        clear_session_cookie(&mut resp);
        // 审计（票 B2b-T7）：只记真正结束了会话的登出（cookie 通道）；
        // Bearer 通道无事可做，不制造空事件。
        state
            .audit
            .insert(
                now_ms(),
                &auth.username,
                sisyphus_persistence::security::audit::AuditEvent::Logout,
                None,
                None,
            )
            .await?;
    }
    Ok(resp)
}

/// 当前用户（SPA 引导用；需认证）。
#[utoipa::path(
    get,
    path = "/api/v1/auth/me",
    tag = "auth",
    responses(
        (status = 200, description = "当前用户名与全局管理员标志", body = MeResponse),
        (status = 401, description = "未认证", body = ErrorBody),
    )
)]
pub async fn me(axum::Extension(auth): axum::Extension<AuthContext>) -> Json<MeResponse> {
    Json(MeResponse {
        username: auth.username,
        is_admin: auth.is_admin,
    })
}

/// 自助改密请求体（票 B2b-T4）。
#[derive(Debug, Deserialize, ToSchema)]
pub struct ChangePasswordRequest {
    /// 当前密码（核验通过才允许改）。
    pub current_password: String,
    /// 新密码（最小长度 8，无复杂度规则）。
    pub new_password: String,
}

/// 自助改密（票 B2b-T4，ADR-0014）：需验当前密码，验错 403 拒绝——不经
/// 管理员即可轮换自己的凭据。只换哈希：既有会话与 PAT 不受牵连（各自有
/// 独立失效途径：登出 / 吊销），管理员代办重置在 [`super::users::reset_password`]。
#[utoipa::path(
    post,
    path = "/api/v1/auth/password",
    tag = "auth",
    request_body = ChangePasswordRequest,
    responses(
        (status = 204, description = "已改密：新密码下次登录生效，既有会话/PAT 不受牵连"),
        (status = 401, description = "未认证", body = ErrorBody),
        (status = 403, description = "当前密码不正确", body = ErrorBody),
        (status = 422, description = "输入校验失败（新密码最小 8 位）", body = ErrorBody),
    )
)]
pub async fn change_password(
    State(state): State<AppState>,
    axum::Extension(auth): axum::Extension<AuthContext>,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let req: ChangePasswordRequest = parse_body(&body)?;
    validate_new_password("new_password", &req.new_password)?;

    // 认证中间件刚核过用户行，这里按 id 再取一次（拿哈希做核验）；行缺失
    // 兜 401 与中间件同形。
    let user = state
        .users
        .get_by_id(auth.user_id)
        .await?
        .ok_or_else(ApiError::unauthorized)?;
    if !verify_password(&req.current_password, &user.password_hash).await {
        return Err(ApiError::forbidden("当前密码不正确"));
    }
    let hash = hash_password(&req.new_password).await;
    state.users.set_password(auth.user_id, &hash).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// 认证中间件（挂在 `/api/v1` 受保护段全局面）：Bearer PAT 或 cookie
/// 会话 → 用户，通过注入 [`AuthContext`]；失败/缺失 401 统一形态。放行面
/// 由路由结构决定（login/Setup 在独立路由段，不经过本中间件）。
///
/// 携 Bearer scheme 的 Authorization 头按显式凭据对待（优先于 cookie，与
/// CSRF 中间件的「Bearer 免疫」同一模型）；其它 scheme（Basic 等）回落
/// cookie 面。会话通道认证通过即顺延（remember_me 30 天 / 缺省 7 天滑动
/// 过期，票 #114）并随响应续发同形态 cookie（持久会话刷新 Max-Age / 会话级
/// 会话续发不带 Max-Age）；PAT 通道无会话动作。
pub async fn require_auth(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    let now = now_ms();

    // Bearer PAT 面：族边界（两族不混用，Agent 族走自己的认证面）→ 哈希
    // 查行（过期与吊销同表为 None）→ 属主未禁用。
    if let Some(token) = bearer_token(req.headers()) {
        if token_family(&token) != Some(TokenFamily::Pat) {
            return ApiError::unauthorized().into_response();
        }
        let hash = token_hash(&token);
        let pat = match state.pats.find_valid_by_hash(&hash, now).await {
            Ok(Some(pat)) => pat,
            Ok(None) => return ApiError::unauthorized().into_response(),
            Err(e) => return ApiError::internal("token lookup", &e).into_response(),
        };
        let user = match active_user_or_reject(&state, pat.user_id).await {
            Ok(user) => user,
            Err(e) => return e.into_response(),
        };
        req.extensions_mut().insert(AuthContext {
            user_id: user.id,
            username: user.username,
            is_admin: user.is_admin,
            channel: AuthChannel::Pat,
        });
        return next.run(req).await;
    }

    // cookie 会话面：session 行（未过期）→ 用户（未禁用）→ 注入上下文 +
    // 滑动顺延。
    let Some(session_id) = cookie_value(req.headers(), SESSION_COOKIE_NAME) else {
        return ApiError::unauthorized().into_response();
    };
    let hash = session_id_hash(&session_id);

    let session = match state.sessions.get_valid(&hash, now).await {
        Ok(Some(session)) => session,
        Ok(None) => return ApiError::unauthorized().into_response(),
        Err(e) => return ApiError::internal("session lookup", &e).into_response(),
    };
    // 会话形态跨请求还原自 session 行（票 #114）：滑动 TTL 与续发 cookie 形态
    // 都按 remember_me 分岔——持久会话顺延 30 天 + 续发带 Max-Age 的 cookie；
    // 会话级会话顺延 7 天 + 续发不带 Max-Age 的 cookie（保持「关浏览器即失效」）。
    let remember_me = session.remember_me;
    let user = match active_user_or_reject(&state, session.user_id).await {
        Ok(user) => user,
        Err(e) => return e.into_response(),
    };
    let ttl_ms = session_ttl_ms(remember_me);
    if let Err(e) = state.sessions.touch(&hash, now + ttl_ms).await {
        return ApiError::internal("session touch", &e).into_response();
    }

    req.extensions_mut().insert(AuthContext {
        user_id: user.id,
        username: user.username,
        is_admin: user.is_admin,
        channel: AuthChannel::Session {
            id_hash: hash.clone(),
        },
    });
    let resp = next.run(req).await;
    // 滑动过期在浏览器侧收口：随认证响应续发同值 cookie（持久会话刷新 Max-Age，
    // 否则浏览器在登录后第 30 天整丢弃 cookie，服务端顺延不再可见）。会话级
    // 会话续发不带 Max-Age 的同值 cookie——保持会话级形态不被升级为持久。
    // handler 已带 Set-Cookie 时（logout 的清空头）不覆盖。
    if !resp.headers().contains_key(header::SET_COOKIE) {
        let mut resp = resp;
        set_session_cookie(&mut resp, &session_id, remember_me);
        return resp;
    }
    resp
}

/// 用户行解析（两通道共用）：按 id 取行且未禁用；缺失/禁用 401、库错 500
/// （响应形态收口在此，通道分支只管各自的凭据查行）。
///
/// 返回 `ApiError` 而非 `Response`：把渲染推迟到调用处，避免 `Result<_, Response>`
/// 的 Err 变体过大触发 clippy::result_large_err。
async fn active_user_or_reject(
    state: &AppState,
    user_id: i64,
) -> Result<sisyphus_persistence::security::users::User, ApiError> {
    match state.users.get_by_id(user_id).await {
        Ok(Some(user)) if !user.disabled => Ok(user),
        Ok(_) => Err(ApiError::unauthorized()),
        Err(e) => Err(ApiError::internal("user lookup", &e)),
    }
}

/// 解析 Bearer 凭据（RFC 7235，scheme 大小写不敏感）：Authorization 头为
/// Bearer scheme 时返回凭据串（可为任意串——查不到行即 401，不在此区分
/// 形态好坏）；其它 scheme / 头缺失返回 `None`（回落 cookie 面）。
/// `pub(crate)`：产物 Agent 面（[`super::artifacts`] 的 agent token 认证）
/// 共用同一解析。
pub(crate) fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, credentials) = value.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| credentials.trim().to_string())
        .filter(|credentials| !credentials.is_empty())
}

/// 建号面的输入校验（setup / register / 全局 admin 建号共用）：用户名
/// 非空 + 字符集/长度，密码最小长度 8（无复杂度规则，ADR-0014）。
pub(crate) fn validate_new_account(username: &str, password: &str) -> Result<(), ApiError> {
    let mut issues = Vec::new();
    if let Some(issue) = username_issue(username) {
        issues.push(issue);
    }
    if let Some(issue) = password_issue("password", password) {
        issues.push(issue);
    }
    if issues.is_empty() {
        Ok(())
    } else {
        Err(ApiError::validation("凭据输入校验失败", issues))
    }
}

/// 单个新密码的校验（自助改密 / 代办重置：只验要写入的那个密码，字段
/// 路径由调用侧给——两处请求体字段名不同）。
pub(crate) fn validate_new_password(path: &str, password: &str) -> Result<(), ApiError> {
    match password_issue(path, password) {
        Some(issue) => Err(ApiError::validation("密码输入校验失败", vec![issue])),
        None => Ok(()),
    }
}

/// 用户名问题项：trim 后非空、1..=64 字符、限字母数字与 `_ . -`——用户名
/// 会进 URL 路径（`/users/{name}`）与登录名，放行 `/`、空格等会让建出来
/// 的号无法寻址。空名与非法字符集合并为一条 issue（同一修正动作）。
fn username_issue(username: &str) -> Option<ValidationIssue> {
    let trimmed = username.trim();
    let charset_ok = !trimmed.is_empty()
        && trimmed.chars().count() <= 64
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    (!charset_ok).then(|| ValidationIssue {
        path: "username".into(),
        message: "用户名须为 1-64 位字母、数字或 _ . -（trim 后生效）".into(),
    })
}

/// 密码问题项：最小长度 8，无复杂度规则（ADR-0014）。
fn password_issue(path: &str, password: &str) -> Option<ValidationIssue> {
    (password.chars().count() < MIN_PASSWORD_LEN).then(|| ValidationIssue {
        path: path.into(),
        message: format!("密码最小长度 {MIN_PASSWORD_LEN}（无复杂度规则）"),
    })
}

/// 从 Cookie 头取指定名的值（值域为 base64url，`split_once('=')` 即安全；
/// csrf 中间件共用）。
pub(crate) fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| k.trim() == name)
        .map(|(_, v)| v.trim().to_string())
}

/// 登录响应下发会话 cookie（HttpOnly + SameSite=Lax + Path=/；v1 不设 Secure）。
/// `remember_me=true`：带 30 天 Max-Age（持久 cookie，关浏览器再开仍登录）；
/// `false`：不带 Max-Age（会话级 cookie，关浏览器即失效）。Max-Age 与服务端
/// 滑动 TTL 同窗口（票 #114）。
fn set_session_cookie(resp: &mut Response, session_id: &str, remember_me: bool) {
    let max_age = if remember_me {
        format!("; Max-Age={REMEMBER_ME_MAX_AGE_SECS}")
    } else {
        String::new()
    };
    let cookie =
        format!("{SESSION_COOKIE_NAME}={session_id}; HttpOnly; SameSite=Lax; Path=/{max_age}");
    insert_set_cookie(resp, &cookie);
}

/// 登出响应清空会话 cookie。
fn clear_session_cookie(resp: &mut Response) {
    let cookie = format!("{SESSION_COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0");
    insert_set_cookie(resp, &cookie);
}

/// 登录限流 429：统一错误形态（detail 携带剩余毫秒）+ 标准 `Retry-After`
/// 头（秒，向上取整、至少 1）。
fn rate_limited(retry_after_ms: i64) -> Response {
    let mut resp = ApiError::too_many_requests(retry_after_ms).into_response();
    let secs = ((retry_after_ms + 999) / 1000).max(1).to_string();
    resp.headers_mut()
        .insert(header::RETRY_AFTER, secs.parse().expect("秒数为合法头值"));
    resp
}

fn insert_set_cookie(resp: &mut Response, cookie: &str) {
    let value =
        axum::http::HeaderValue::from_str(cookie).expect("cookie 只含 base64url 与 ASCII 属性");
    resp.headers_mut().insert(header::SET_COOKIE, value);
}

/// 登录成功审计事件（login handler 记账；时间取业务写入同一取值）。
async fn record_login_success(state: &AppState, username: &str, now: i64) -> Result<(), ApiError> {
    state
        .audit
        .insert(
            now,
            username,
            sisyphus_persistence::security::audit::AuditEvent::LoginSuccess,
            None,
            None,
        )
        .await?;
    Ok(())
}

/// 登录失败审计事件（失败即记账；用户不存在与密码错误同记，detail 无目标
/// 区分——与 401 响应形态一致）。
async fn record_login_failure(state: &AppState, username: &str, now: i64) -> Result<(), ApiError> {
    state
        .audit
        .insert(
            now,
            username,
            sisyphus_persistence::security::audit::AuditEvent::LoginFailure,
            None,
            None,
        )
        .await?;
    Ok(())
}

/// 用户枚举诱饵哈希（惰性生成一次，经 spawn_blocking 不占执行器线程；
/// 与真实验证同参数，等耗时）。
async fn dummy_hash() -> String {
    static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    if let Some(hash) = DUMMY.get() {
        return hash.clone();
    }
    let hash = hash_password("dummy-password").await;
    let _ = DUMMY.set(hash.clone());
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_value_parses_target_among_others() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            "other=1; sisyphus_session=abc123_-; last=x"
                .parse()
                .unwrap(),
        );
        assert_eq!(
            cookie_value(&headers, SESSION_COOKIE_NAME).as_deref(),
            Some("abc123_-")
        );
        assert_eq!(cookie_value(&headers, "absent"), None);

        let headers = HeaderMap::new();
        assert_eq!(cookie_value(&headers, SESSION_COOKIE_NAME), None);
    }

    #[test]
    fn bearer_token_parses_scheme_and_rejects_other_forms() {
        let auth = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::AUTHORIZATION, value.parse().unwrap());
            headers
        };

        // scheme 大小写不敏感（RFC 7235）；凭据串原样透传（查不到行即 401）。
        assert_eq!(
            bearer_token(&auth("Bearer sis_abc")).as_deref(),
            Some("sis_abc")
        );
        assert_eq!(
            bearer_token(&auth("bearer sis_abc")).as_deref(),
            Some("sis_abc")
        );

        // 非 Bearer scheme：回落 cookie 面；空凭据：不当 Bearer 处理。
        assert_eq!(bearer_token(&auth("Basic dXNlcjpwYXNz")), None);
        assert_eq!(bearer_token(&auth("Bearer")), None);
        assert_eq!(bearer_token(&auth("Bearer ")), None);
        assert_eq!(bearer_token(&auth("Bearer   ")), None);

        // 头缺失 / 非法 ASCII：None。
        assert_eq!(bearer_token(&HeaderMap::new()), None);
    }

    #[test]
    fn validate_new_account_enforces_username_charset_and_min_password() {
        assert!(validate_new_account("root", "12345678").is_ok());
        assert!(
            validate_new_account("  alice.dev-2  ", "12345678").is_ok(),
            "trim 后合法"
        );
        // 长口令无复杂度要求：纯数字也过。
        assert!(validate_new_account("root", "12345678901234567890").is_ok());
        // 64 字符上限边界。
        assert!(validate_new_account(&"a".repeat(64), "12345678").is_ok());

        // 空名 / 空白名 / 非法字符（会破坏 /users/{name} 寻址）/ 超长：
        // 422 且定位 username。
        for bad in ["", "   ", "张三", "a/b", "a b", &"a".repeat(65)] {
            let err = validate_new_account(bad, "12345678").unwrap_err();
            assert_eq!(
                err.status_code(),
                StatusCode::UNPROCESSABLE_ENTITY,
                "{bad:?}"
            );
            assert_eq!(
                username_issue(bad).expect("同输入应产生 issue").path,
                "username",
                "{bad:?} 应定位 username"
            );
        }

        // 短密码：422（无复杂度规则，只钉长度）。
        let err = validate_new_account("root", "short").unwrap_err();
        assert_eq!(err.status_code(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            password_issue("password", "short")
                .expect("短密码应产生 issue")
                .path,
            "password"
        );

        // 单密码校验的路径参数（改密请求体字段名不同）。
        assert!(validate_new_password("new_password", "12345678").is_ok());
        assert_eq!(
            validate_new_password("new_password", "short")
                .unwrap_err()
                .status_code(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
}
