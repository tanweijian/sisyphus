//! 全局 SMTP 配置端点（票 B5-T5，ADR-0014/0015）。
//!
//! - **GET /api/v1/config/smtp**（全局 admin）：读脱敏——回 `configured` 布尔 +
//!   非机密配置字段 + `password_set` 布尔，密码值永不出 API 面。
//! - **PUT /api/v1/config/smtp**（全局 admin）：写全量——host/port/username/tls
//!   /from_address + 可选 password（`None`=保留旧密码、`Some`=更新、空串=清空），
//!   密码经 XChaCha20-Poly1305 加密落库（复用机密同套，ADR-0015），变更入审计
//!   （`smtp_config_changed`，detail 只记非机密配置 + `password_changed` 布尔，
//!   密码值永不落审计——与机密同纪律）。返回脱敏态（与 GET 同形）。
//!
//! 全局资源、全局 admin 档（ADR-0014）；实例设置单行表（id=1），SMTP 修改立即生效。

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::auth::map_identity_error;
use super::error::{ApiError, ErrorBody, parse_body};
use super::policy::RequireGlobalAdmin;
use crate::identity::{Application as IdentityApplication, PutSmtpInput, SmtpConfigView};
use sisyphus_store::database::now_ms;
use sisyphus_store::smtp_config::SmtpTls;

// ---------------------------------------------------------------------------
// DTO
// ---------------------------------------------------------------------------

/// 脱敏的全局 SMTP 配置（GET 回形 / PUT 回形；密码值不回，回 `password_set` 布尔）。
#[derive(Debug, Serialize, ToSchema)]
pub struct SmtpConfigResponse {
    /// SMTP 主机。
    pub host: String,
    /// SMTP 端口。
    pub port: i64,
    /// SMTP AUTH 用户名（可空——无认证）。
    pub username: Option<String>,
    /// 加密模式。
    pub tls: SmtpTls,
    /// 发件人地址（邮件 From）。
    pub from_address: String,
    /// 是否已设密码（密码值永不回显——只回布尔，ADR-0015 脱敏纪律）。
    pub password_set: bool,
}

impl From<SmtpConfigView> for SmtpConfigResponse {
    fn from(row: SmtpConfigView) -> Self {
        Self {
            host: row.host,
            port: row.port,
            username: row.username,
            tls: row.tls,
            from_address: row.from_address,
            password_set: row.password_set,
        }
    }
}

/// GET 响应：是否已配置 + 脱敏配置（未配置时 `config` 省略）。
#[derive(Debug, Serialize, ToSchema)]
pub struct SmtpConfigState {
    /// 是否已配置 SMTP（实例设置的 smtp_host 非空）。
    pub configured: bool,
    /// 脱敏配置（未配置时省略）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<SmtpConfigResponse>,
}

/// PUT 请求：全量写。`password` 可选——`None`=保留旧密码、`Some`(非空)=更新、
/// `Some`(空串)=清空。
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SmtpConfigRequest {
    /// SMTP 主机。
    pub host: String,
    /// SMTP 端口（1..=65535）。
    pub port: i64,
    /// SMTP AUTH 用户名（可空——无认证）。
    #[serde(default)]
    pub username: Option<String>,
    /// 加密模式（none / starttls / implicit）。
    pub tls: SmtpTls,
    /// 发件人地址（邮件 From）。
    pub from_address: String,
    /// 密码（可选：`None`=保留旧、`Some`=更新/空串清空；值永不回显）。
    #[serde(default)]
    pub password: Option<String>,
}

// ---------------------------------------------------------------------------
// 端点
// ---------------------------------------------------------------------------

/// 读全局 SMTP 配置（脱敏）。
#[utoipa::path(
    get,
    path = "/api/v1/config/smtp",
    tag = "config",
    responses(
        (status = 200, body = SmtpConfigState, description = "全局 SMTP 配置脱敏态（未配置时 configured=false、config 省略）"),
        (status = 401, description = "未认证", body = ErrorBody),
        (status = 403, description = "权限不足（需全局 admin）", body = ErrorBody),
    )
)]
pub(crate) async fn get(
    State(app): State<IdentityApplication>,
    RequireGlobalAdmin(_auth): RequireGlobalAdmin,
) -> Result<Json<SmtpConfigState>, ApiError> {
    let config = app
        .smtp_config()
        .await
        .map_err(map_identity_error)?
        .map(Into::into);
    Ok(Json(SmtpConfigState {
        configured: config.is_some(),
        config,
    }))
}

/// 写全局 SMTP 配置（全量；密码加密落库 + 变更入审计）。
#[utoipa::path(
    put,
    path = "/api/v1/config/smtp",
    tag = "config",
    request_body = SmtpConfigRequest,
    responses(
        (status = 200, body = SmtpConfigState, description = "实例设置已保存并立即生效，回脱敏态；密码省略或 null 保留、非空替换、空串清除"),
        (status = 401, description = "未认证", body = ErrorBody),
        (status = 403, description = "权限不足（需全局 admin）", body = ErrorBody),
        (status = 422, description = "输入校验失败", body = ErrorBody),
    )
)]
pub(crate) async fn put(
    State(app): State<IdentityApplication>,
    RequireGlobalAdmin(auth): RequireGlobalAdmin,
    body: Bytes,
) -> Result<Json<SmtpConfigState>, ApiError> {
    let req: SmtpConfigRequest = parse_body(&body)?;
    let config = app
        .put_smtp(
            &auth.username,
            PutSmtpInput {
                host: req.host,
                port: req.port,
                username: req.username,
                tls: req.tls,
                from_address: req.from_address,
                password: req.password,
                now: now_ms(),
            },
        )
        .await
        .map_err(map_identity_error)?;
    Ok(Json(SmtpConfigState {
        configured: true,
        config: Some(config.into()),
    }))
}
