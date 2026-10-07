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
use axum::Router;
use axum::body::Bytes;
use axum::extract::ConnectInfo;
use axum::extract::Request;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::http::header;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use serde::Serialize;
use std::net::SocketAddr;
use utoipa::ToSchema;

use super::error::{ApiError, ErrorBody, ValidationIssue, parse_body};
#[cfg(test)]
use crate::auth::MIN_PASSWORD_LEN;
use crate::auth::{REMEMBER_ME_MAX_AGE_SECS, SESSION_COOKIE_NAME};
use crate::identity::{
    Application as IdentityApplication, Error as IdentityError, LoginInput, ValidationKind,
};
use crate::setup::{Application as SetupApplication, Error as SetupError};
use crate::setup_access::{COOKIE_NAME as SETUP_COOKIE_NAME, TTL_SECS, VerifyResult};
use sisyphus_store::database::now_ms;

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
    /// Optional complete S3 connection; defaults for prefix and path style may be omitted.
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

/// Initial S3 connection. Both credentials are required when configuring it.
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

pub(crate) fn setup_routes<S>(app: SetupApplication) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/auth/setup-status", get(setup_status))
        .route("/auth/setup/verify", post(setup_verify))
        .route("/auth/setup/config", get(setup_config))
        .route("/auth/setup/database", post(setup_database))
        .route("/auth/setup/complete", post(setup_complete))
        .with_state(app)
}

/// Return the public, read-only setup state.
#[utoipa::path(
    get,
    path = "/api/v1/auth/setup-status",
    tag = "auth",
    responses((status = 200, description = "是否需要初始化引导", body = SetupStatusResponse))
)]
pub(crate) async fn setup_status(
    State(app): State<SetupApplication>,
) -> Result<Json<SetupStatusResponse>, ApiError> {
    Ok(Json(SetupStatusResponse {
        setup_needed: app.setup_needed().await.map_err(map_setup_error)?,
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
pub(crate) async fn setup_verify(
    State(app): State<SetupApplication>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    app.ensure_needed().await.map_err(map_setup_error)?;
    require_setup_origin(&headers)?;
    let req: SetupVerifyRequest = parse_body(&body)?;
    match app
        .verify(&req.token, addr.ip(), now_ms())
        .await
        .map_err(map_setup_error)?
    {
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

fn map_setup_error(error: SetupError) -> ApiError {
    match error {
        SetupError::NotFound => ApiError::not_found(),
        SetupError::Unauthorized => ApiError::unauthorized(),
        SetupError::Validation { message, issues } => ApiError::validation(
            message,
            issues
                .into_iter()
                .map(|issue| ValidationIssue {
                    path: issue.path,
                    message: issue.message,
                })
                .collect(),
        ),
        SetupError::Conflict(message) => ApiError::conflict(message),
        SetupError::Storage => ApiError::internal("setup application", &"持久化失败"),
    }
}

fn require_setup_origin(headers: &HeaderMap) -> Result<(), ApiError> {
    if super::csrf::setup_write_allowed(headers) {
        Ok(())
    } else {
        Err(ApiError::csrf_rejected())
    }
}

/// Read the effective startup data directory under Setup authorization.
#[utoipa::path(
    get,
    path = "/api/v1/auth/setup/config",
    tag = "auth",
    responses((status = 200, description = "需要 Setup 授权的配置视图", body = SetupConfigResponse),
        (status = 401, description = "Setup 授权缺失或过期", body = ErrorBody))
)]
pub(crate) async fn setup_config(
    State(app): State<SetupApplication>,
    headers: HeaderMap,
) -> Result<Json<SetupConfigResponse>, ApiError> {
    let grant = cookie_value(&headers, SETUP_COOKIE_NAME).unwrap_or_default();
    let view = app
        .config(&grant, now_ms())
        .await
        .map_err(map_setup_error)?;
    Ok(Json(view.into()))
}

/// Active startup paths; all are display-only until Server restart.
#[derive(Debug, Serialize, ToSchema)]
pub struct SetupConfigResponse {
    /// Authorized preparation phase; public setup-status remains boolean-only.
    pub state: SetupState,
    /// Database choice is present while the installation can still select or repair a backend.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<SetupDatabaseResponse>,
    /// Directory containing startup config.toml, including saved database connection settings.
    pub config_dir: SetupPathResponse,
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

impl From<crate::setup::ConfigView> for SetupConfigResponse {
    fn from(view: crate::setup::ConfigView) -> Self {
        Self {
            state: match view.state {
                crate::setup::Phase::Unselected => SetupState::Unselected,
                crate::setup::Phase::PreparationFailed => SetupState::PreparationFailed,
                crate::setup::Phase::DatabaseReady => SetupState::DatabaseReady,
            },
            database: view.database.map(Into::into),
            config_dir: SetupPathResponse::from_value(view.config_dir),
            data_dir: SetupPathResponse::from_value(view.data_dir),
            local_artifacts: SetupPathResponse::from_value(view.local_artifacts),
            master_key_path: SetupPathResponse::from_value(view.master_key_path),
            retention_days: SetupRetentionResponse::from_value(view.retention_days),
            log_retention_days: SetupRetentionResponse::from_value(view.log_retention_days),
            build_data_backend: SetupTextResponse::from_value(view.build_data_backend),
            s3: SetupS3Response {
                configured: view.s3.configured,
                endpoint: SetupTextResponse::from_value(view.s3.endpoint),
                region: SetupTextResponse::from_value(view.s3.region),
                bucket: SetupTextResponse::from_value(view.s3.bucket),
                prefix: SetupTextResponse::from_value(view.s3.prefix),
                path_style: SetupBoolResponse::from_value(view.s3.path_style),
                ca_path: SetupTextResponse::from_value(view.s3.ca_path),
                access_key_id: SetupSecretResponse::from_value(view.s3.access_key_id),
                secret_access_key: SetupSecretResponse::from_value(view.s3.secret_access_key),
            },
            restart_required: false,
        }
    }
}

/// Relational backend selection and editable PostgreSQL connection fields.
#[derive(Debug, Serialize, ToSchema)]
pub struct SetupDatabaseResponse {
    /// Effective backend choice and its provenance.
    pub backend: SetupTextResponse,
    /// PostgreSQL fields displayed when that backend is selected or configurable.
    pub postgres: SetupPostgresResponse,
}

impl From<crate::setup::DatabaseView> for SetupDatabaseResponse {
    fn from(view: crate::setup::DatabaseView) -> Self {
        Self {
            backend: SetupTextResponse::from_value(view.backend),
            postgres: SetupPostgresResponse {
                host: SetupTextResponse::from_value(view.postgres.host),
                port: SetupNumberResponse::from_value(view.postgres.port),
                database: SetupTextResponse::from_value(view.postgres.database),
                username: SetupTextResponse::from_value(view.postgres.username),
                password: SetupSecretResponse::from_value(view.postgres.password),
                tls: SetupTextResponse::from_value(view.postgres.tls),
                ca_path: SetupTextResponse::from_value(view.postgres.ca_path),
            },
        }
    }
}

/// PostgreSQL Setup form fields.
#[derive(Debug, Serialize, ToSchema)]
pub struct SetupPostgresResponse {
    /// Server host name or address.
    pub host: SetupTextResponse,
    /// Server TCP port.
    pub port: SetupNumberResponse,
    /// Pre-created database name.
    pub database: SetupTextResponse,
    /// Dedicated application account.
    pub username: SetupTextResponse,
    /// Password presence and editability; the value is never returned.
    pub password: SetupSecretResponse,
    /// TLS verification mode.
    pub tls: SetupTextResponse,
    /// Optional trusted CA file path.
    pub ca_path: SetupTextResponse,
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
    fn from_value(value: crate::setup::Value<String>) -> Self {
        Self {
            value: value.value,
            source: value.source.as_str().into(),
            editable: value.editable,
        }
    }
}

/// Effective numeric setting with provenance and editability.
#[derive(Debug, Serialize, ToSchema)]
pub struct SetupNumberResponse {
    /// Effective numeric value.
    pub value: u16,
    /// Configuration source.
    pub source: String,
    /// Whether Setup may persist a replacement.
    pub editable: bool,
}

impl SetupNumberResponse {
    fn from_value(value: crate::setup::Value<u16>) -> Self {
        Self {
            value: value.value,
            source: value.source.as_str().into(),
            editable: value.editable,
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
    fn from_value(value: crate::setup::Value<bool>) -> Self {
        Self {
            value: value.value,
            source: value.source.as_str().into(),
            editable: value.editable,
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
    fn from_value(value: crate::setup::Secret) -> Self {
        Self {
            configured: value.configured,
            source: value.source.as_str().into(),
            editable: value.editable,
        }
    }
}

/// Effective S3 settings available to an authorized deployer.
#[derive(Debug, Serialize, ToSchema)]
pub struct SetupS3Response {
    /// Whether S3 has been configured for first activation.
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
    fn from_value(value: crate::setup::Value<std::path::PathBuf>) -> Self {
        Self {
            value: value.value.display().to_string(),
            source: value.source.as_str().into(),
            editable: value.editable,
        }
    }
}

/// Initial database retention defaults; valid submitted values apply on first activation.
#[derive(Debug, Serialize, ToSchema)]
pub struct SetupRetentionResponse {
    /// Initial retention default.
    pub value: i64,
    /// Startup provenance.
    pub source: String,
    /// Whether Setup may save an initial database value.
    pub editable: bool,
    /// Whether the persisted value waits for restart.
    pub restart_required: bool,
}

impl SetupRetentionResponse {
    fn from_value(value: crate::setup::Value<i64>) -> Self {
        Self {
            value: value.value,
            source: value.source.as_str().into(),
            editable: value.editable,
            restart_required: false,
        }
    }
}

/// Authorized Setup lifecycle state; never included in public setup-status.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetupState {
    /// No database is ready.
    Unselected,
    /// The previous preparation failed and may be retried.
    PreparationFailed,
    /// Database prepared, first administrator still required.
    DatabaseReady,
    /// First administrator, audit and initialization marker committed.
    Completed,
}

/// Database selection is separate from first-administrator creation.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetupDatabaseRequest {
    /// Selected relational backend.
    pub database_backend: Option<String>,
    /// Setup-owned PostgreSQL connection parameters.
    pub postgres: Option<SetupPostgresRequest>,
}

#[utoipa::path(post, path = "/api/v1/auth/setup/database", tag = "auth",
    request_body = SetupDatabaseRequest,
    responses((status = 200, description = "数据库已就绪", body = SetupConfigResponse),
        (status = 401, description = "Setup 授权缺失或过期", body = ErrorBody)))]
pub(crate) async fn setup_database(
    State(app): State<SetupApplication>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<SetupConfigResponse>, ApiError> {
    let grant = cookie_value(&headers, SETUP_COOKIE_NAME).unwrap_or_default();
    app.authorize(&grant, now_ms())
        .await
        .map_err(map_setup_error)?;
    require_setup_origin(&headers)?;
    let req: SetupDatabaseRequest = parse_body(&body)?;
    app.initialize_database(
        &grant,
        req.database_backend,
        req.postgres.map(|pg| crate::setup::PostgresInput {
            host: pg.host,
            port: pg.port,
            database: pg.database,
            username: pg.username,
            password: pg.password,
            tls: pg.tls,
            ca_path: pg.ca_path,
        }),
    )
    .await
    .map_err(map_setup_error)?;
    Ok(Json(
        app.config(&grant, now_ms())
            .await
            .map_err(map_setup_error)?
            .into(),
    ))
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
pub(crate) async fn setup_complete(
    State(app): State<SetupApplication>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let grant = cookie_value(&headers, SETUP_COOKIE_NAME).unwrap_or_default();
    app.authorize(&grant, now_ms())
        .await
        .map_err(map_setup_error)?;
    require_setup_origin(&headers)?;
    let req: SetupCompleteRequest = super::error::parse_secret_body(&body)?;
    let completed = app
        .complete(&grant, setup_complete_input(req))
        .await
        .map_err(map_setup_error)?;
    let mut response = (
        StatusCode::CREATED,
        Json(SetupCompleteResponse {
            state: SetupState::Completed,
            username: completed.username,
            is_admin: completed.is_admin,
            restart_required: completed.restart_required,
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

fn setup_complete_input(req: SetupCompleteRequest) -> crate::setup::CompleteInput {
    crate::setup::CompleteInput {
        username: req.username,
        password: req.password,
        database_backend: req.database_backend,
        postgres: req.postgres.map(|postgres| crate::setup::PostgresInput {
            host: postgres.host,
            port: postgres.port,
            database: postgres.database,
            username: postgres.username,
            password: postgres.password,
            tls: postgres.tls,
            ca_path: postgres.ca_path,
        }),
        retention_days: req.retention_days,
        log_retention_days: req.log_retention_days,
        build_data_backend: req.build_data_backend,
        s3: req.s3.map(|s3| crate::setup::S3Input {
            endpoint: s3.endpoint,
            region: s3.region,
            bucket: s3.bucket,
            prefix: s3.prefix,
            access_key_id: s3.access_key_id,
            secret_access_key: s3.secret_access_key,
            path_style: s3.path_style,
            ca_path: s3.ca_path,
        }),
    }
}

/// Setup completion response makes the restart boundary explicit to API clients.
#[derive(Debug, Serialize, ToSchema)]
pub struct SetupCompleteResponse {
    /// Final lifecycle state. Further Setup authorization is invalid.
    pub state: SetupState,
    /// Newly created administrator username.
    pub username: String,
    /// Whether the new user is a global administrator.
    pub is_admin: bool,
    /// Always false: first-run settings are used by same-process activation.
    pub restart_required: bool,
}

/// 自注册（ADR-0014）：数据库实例设置的注册开关（默认关）在当前启动快照
/// 中打开时自建**非管理员**账号；管理页面保存后须重启生效。关闭时一律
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
pub(crate) async fn register(
    State(app): State<IdentityApplication>,
    body: Bytes,
) -> Result<(StatusCode, Json<MeResponse>), ApiError> {
    let req: CredentialsRequest = parse_body(&body)?;
    let user = app
        .register(req.username, req.password, now_ms())
        .await
        .map_err(map_identity_error)?;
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
pub(crate) async fn login(
    State(app): State<IdentityApplication>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let req: CredentialsRequest = parse_body(&body)?;
    let login = match app
        .login(LoginInput {
            ip: addr.ip().to_string(),
            username: req.username,
            password: req.password,
            remember_me: req.remember_me,
            now: now_ms(),
        })
        .await
    {
        Ok(login) => login,
        Err(IdentityError::RateLimited(remaining)) => return Ok(rate_limited(remaining)),
        Err(error) => return Err(map_identity_error(error)),
    };
    let me = MeResponse {
        username: login.user.username,
        is_admin: login.user.is_admin,
    };
    let mut resp = (StatusCode::OK, Json(me)).into_response();
    set_session_cookie(&mut resp, &login.session_id, login.remember_me);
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
pub(crate) async fn logout(
    State(app): State<IdentityApplication>,
    axum::Extension(auth): axum::Extension<AuthContext>,
) -> Result<Response, ApiError> {
    let mut resp = StatusCode::NO_CONTENT.into_response();
    let id_hash = match &auth.channel {
        AuthChannel::Session { id_hash } => Some(id_hash.as_str()),
        AuthChannel::Pat => None,
    };
    app.logout(id_hash, &auth.username, now_ms())
        .await
        .map_err(map_identity_error)?;
    if id_hash.is_some() {
        clear_session_cookie(&mut resp);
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
pub(crate) async fn change_password(
    State(app): State<IdentityApplication>,
    axum::Extension(auth): axum::Extension<AuthContext>,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let req: ChangePasswordRequest = parse_body(&body)?;
    app.change_password(auth.user_id, &req.current_password, &req.new_password)
        .await
        .map_err(map_identity_error)?;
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
pub(crate) async fn require_auth(
    State(app): State<IdentityApplication>,
    mut req: Request,
    next: Next,
) -> Response {
    let now = now_ms();

    // Bearer PAT 面：族边界（两族不混用，Agent 族走自己的认证面）→ 哈希
    // 查行（过期与吊销同表为 None）→ 属主未禁用。
    if let Some(token) = bearer_token(req.headers()) {
        let user = match app.authenticate_pat(&token, now).await {
            Ok(user) => user,
            Err(error) => return map_identity_error(error).into_response(),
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
    let authenticated = match app.authenticate_session(&session_id, now).await {
        Ok(authenticated) => authenticated,
        Err(error) => return map_identity_error(error).into_response(),
    };

    req.extensions_mut().insert(AuthContext {
        user_id: authenticated.user.id,
        username: authenticated.user.username,
        is_admin: authenticated.user.is_admin,
        channel: AuthChannel::Session {
            id_hash: authenticated.id_hash,
        },
    });
    let resp = next.run(req).await;
    // 滑动过期在浏览器侧收口：随认证响应续发同值 cookie（持久会话刷新 Max-Age，
    // 否则浏览器在登录后第 30 天整丢弃 cookie，服务端顺延不再可见）。会话级
    // 会话续发不带 Max-Age 的同值 cookie——保持会话级形态不被升级为持久。
    // handler 已带 Set-Cookie 时（logout 的清空头）不覆盖。
    if !resp.headers().contains_key(header::SET_COOKIE) {
        let mut resp = resp;
        set_session_cookie(
            &mut resp,
            &authenticated.session_id,
            authenticated.remember_me,
        );
        return resp;
    }
    resp
}

/// 用户行解析（两通道共用）：按 id 取行且未禁用；缺失/禁用 401、库错 500
/// （响应形态收口在此，通道分支只管各自的凭据查行）。
///
/// 返回 `ApiError` 而非 `Response`：把渲染推迟到调用处，避免 `Result<_, Response>`
/// 的 Err 变体过大触发 clippy::result_large_err。
pub(crate) fn map_identity_error(error: IdentityError) -> ApiError {
    match error {
        IdentityError::Validation(kind, issues) => {
            let message = match kind {
                ValidationKind::Credentials => "凭据输入校验失败",
                ValidationKind::Password => "密码输入校验失败",
                ValidationKind::Smtp => "SMTP 配置校验失败",
                ValidationKind::InstanceSettings => "实例设置校验失败",
                ValidationKind::BuildStorage => "构建存储配置校验失败",
                ValidationKind::ArtifactTransfer => "产物传输设置校验失败",
            };
            ApiError::validation(
                message,
                issues
                    .into_iter()
                    .map(|issue| ValidationIssue {
                        path: issue.path,
                        message: issue.message,
                    })
                    .collect(),
            )
        }
        IdentityError::Unauthorized => ApiError::unauthorized(),
        IdentityError::Forbidden(message) => ApiError::forbidden(message),
        IdentityError::NotFound(message) => ApiError::resource_not_found(message),
        IdentityError::Precondition(message) => ApiError::precondition_failed(message),
        IdentityError::Conflict(message) => ApiError::conflict(message),
        IdentityError::RateLimited(remaining) => ApiError::too_many_requests(remaining),
        IdentityError::S3NotConfigured => ApiError::conflict("未配置 S3 后端，无法测试连接"),
        IdentityError::Storage => ApiError::internal("identity application", &"持久化失败"),
        IdentityError::SessionGeneration => {
            ApiError::internal("session create", &"连续撞主键，随机源疑似异常")
        }
        IdentityError::Encryption => ApiError::internal("identity encryption", &"加密失败"),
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
#[cfg(test)]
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
#[cfg(test)]
pub(crate) fn validate_new_password(path: &str, password: &str) -> Result<(), ApiError> {
    match password_issue(path, password) {
        Some(issue) => Err(ApiError::validation("密码输入校验失败", vec![issue])),
        None => Ok(()),
    }
}

/// 用户名问题项：trim 后非空、1..=64 字符、限字母数字与 `_ . -`——用户名
/// 会进 URL 路径（`/users/{name}`）与登录名，放行 `/`、空格等会让建出来
/// 的号无法寻址。空名与非法字符集合并为一条 issue（同一修正动作）。
#[cfg(test)]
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
#[cfg(test)]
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
