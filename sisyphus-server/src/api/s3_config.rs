//! Database-owned build storage: redacted settings and connection validation.

use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::artifact_repository::S3BackendDto;
use super::auth::map_identity_error;
use super::error::parse_secret_body;
use super::error::{ApiError, ErrorBody};
use super::policy::RequireGlobalAdmin;
use crate::build_storage as storage;
use crate::identity::Application as IdentityApplication;
use axum::body::Bytes;

/// HTTP representation of S3SettingsView.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct S3SettingsView {
    /// HTTP(S) endpoint.
    pub endpoint: String,
    /// Signing region.
    pub region: String,
    /// Bucket.
    pub bucket: String,
    /// Object prefix.
    pub prefix: String,
    /// Path-style addressing.
    pub path_style: bool,
    /// Extra TLS CA file.
    pub ca_path: Option<String>,
    /// Both required credentials have been saved.
    pub credentials_configured: bool,
}

/// HTTP representation of StorageView.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct StorageView {
    /// Common artifact and log archive destination for new builds.
    pub build_data_backend: String,
    /// NULL explicitly means unconfigured.
    pub s3: Option<S3SettingsView>,
}

/// HTTP representation of StorageInput.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StorageInput {
    /// local or s3; default choice is always local.
    pub build_data_backend: String,
    /// NULL clears S3 only when no S3 build or object references remain.
    pub s3: Option<S3Input>,
}

/// HTTP representation of S3Input.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct S3Input {
    /// HTTP(S) endpoint.
    pub endpoint: String,
    /// Signing region.
    pub region: String,
    /// Bucket.
    pub bucket: String,
    /// Object prefix.
    pub prefix: String,
    /// Path-style addressing.
    pub path_style: bool,
    /// Extra CA file; relative paths resolve from the data directory.
    pub ca_path: Option<String>,
    /// Replacement access key; omit to keep.
    pub access_key_id: Option<String>,
    /// Replacement secret key; omit to keep.
    pub secret_access_key: Option<String>,
}

impl From<storage::StorageView> for StorageView {
    fn from(value: storage::StorageView) -> Self {
        Self {
            build_data_backend: value.build_data_backend,
            s3: value.s3.map(|s3| S3SettingsView {
                endpoint: s3.endpoint,
                region: s3.region,
                bucket: s3.bucket,
                prefix: s3.prefix,
                path_style: s3.path_style,
                ca_path: s3.ca_path,
                credentials_configured: s3.credentials_configured,
            }),
        }
    }
}
impl From<StorageInput> for storage::StorageInput {
    fn from(value: StorageInput) -> Self {
        Self {
            build_data_backend: value.build_data_backend,
            s3: value.s3.map(|s3| storage::S3Input {
                endpoint: s3.endpoint,
                region: s3.region,
                bucket: s3.bucket,
                prefix: s3.prefix,
                path_style: s3.path_style,
                ca_path: s3.ca_path,
                access_key_id: s3.access_key_id,
                secret_access_key: s3.secret_access_key,
            }),
        }
    }
}

/// 脱敏的 S3 配置态。
#[derive(Debug, Serialize, ToSchema)]
pub struct S3ConfigState {
    /// Saved database values (credentials redacted).
    pub saved: StorageView,
    /// Current immutable process snapshot.
    pub effective: StorageView,
    /// Saved values differ from the process snapshot.
    pub restart_required: bool,
    /// Changed storage group fields.
    pub pending_restart: Vec<String>,
    /// Current process has an enabled, validated S3 client.
    pub configured: bool,
    /// 非机密字段（未配置时省略）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<S3BackendDto>,
}

/// 单步自检结果。
#[derive(Debug, Serialize, ToSchema)]
pub struct S3TestCheckDto {
    /// 操作名。
    pub op: String,
    /// 是否成功。
    pub ok: bool,
    /// 失败说明（不含凭据）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// 管理员显式连接测试报告。
#[derive(Debug, Serialize, ToSchema)]
pub struct S3TestReportDto {
    /// 全部步骤成功。
    pub ok: bool,
    /// 逐步结果。
    pub checks: Vec<S3TestCheckDto>,
}

/// 读全局 S3 配置（脱敏，无凭据）。
#[utoipa::path(
    get,
    path = "/api/v1/config/s3",
    tag = "config",
    responses(
        (status = 200, body = S3ConfigState, description = "脱敏 S3 配置（凭据不回显）"),
        (status = 401, description = "未认证", body = ErrorBody),
        (status = 403, description = "权限不足（需全局 admin）", body = ErrorBody),
    )
)]
pub(crate) async fn get(
    State(app): State<IdentityApplication>,
    RequireGlobalAdmin(_auth): RequireGlobalAdmin,
) -> Result<Json<S3ConfigState>, ApiError> {
    let crate::build_storage::SettingsView {
        saved,
        effective,
        pending_restart,
    } = app.storage_settings().await.map_err(map_identity_error)?;
    let restart_required = !pending_restart.is_empty();
    let saved = saved.into();
    let effective = effective.into();
    Ok(Json(match app.s3_config() {
        Some(view) => S3ConfigState {
            saved,
            effective,
            restart_required,
            pending_restart,
            configured: true,
            config: Some(S3BackendDto {
                endpoint: view.endpoint,
                region: view.region,
                bucket: view.bucket,
                prefix: view.prefix,
                path_style: view.path_style,
            }),
        },
        None => S3ConfigState {
            saved,
            effective,
            restart_required,
            pending_restart,
            configured: false,
            config: None,
        },
    }))
}

/// Save validated build storage atomically; restart to apply.
#[utoipa::path(put, path = "/api/v1/config/s3", tag = "config", request_body = StorageInput,
    responses((status = 200, body = S3ConfigState, description = "已保存；重启生效"),
        (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
        (status = 409, body = ErrorBody), (status = 422, body = ErrorBody))) ]
pub(crate) async fn put(
    State(app): State<IdentityApplication>,
    RequireGlobalAdmin(auth): RequireGlobalAdmin,
    body: Bytes,
) -> Result<Json<S3ConfigState>, ApiError> {
    let input: StorageInput = parse_secret_body(&body)?;
    app.put_storage(&auth.username, input.into())
        .await
        .map_err(map_identity_error)?;
    get(State(app), RequireGlobalAdmin(auth)).await
}

/// 管理员显式测试 S3 契约（PUT/HEAD/Range GET/复制/multipart，并清理探针）。
#[utoipa::path(
    post,
    path = "/api/v1/config/s3/test-connection",
    tag = "config",
    request_body = Option<StorageInput>,
    responses(
        (status = 200, body = S3TestReportDto, description = "逐步测试结果（失败不泄露凭据）"),
        (status = 401, description = "未认证", body = ErrorBody),
        (status = 403, description = "权限不足（需全局 admin）", body = ErrorBody),
        (status = 409, description = "未配置 S3", body = ErrorBody),
        (status = 422, description = "存储配置校验失败", body = ErrorBody),
    )
)]
pub(crate) async fn test_connection(
    State(app): State<IdentityApplication>,
    RequireGlobalAdmin(_auth): RequireGlobalAdmin,
    body: Bytes,
) -> Result<Json<S3TestReportDto>, ApiError> {
    let input: Option<StorageInput> = if body.is_empty() {
        None
    } else {
        Some(parse_secret_body(&body)?)
    };
    let report = app
        .test_s3(input.map(Into::into))
        .await
        .map_err(map_identity_error)?;
    Ok(Json(S3TestReportDto {
        ok: report.ok,
        checks: report
            .checks
            .into_iter()
            .map(|c| S3TestCheckDto {
                op: c.op,
                ok: c.ok,
                detail: c.detail,
            })
            .collect(),
    }))
}
