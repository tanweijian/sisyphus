//! 全局 S3 配置只读脱敏与连接自检（票 #122，ADR-0026）。
//! 配置本身来自启动文件/环境，不提供 PUT；凭据永不回显。

use axum::Json;
use axum::extract::State;
use serde::Serialize;
use utoipa::ToSchema;

use super::artifact_repository::S3BackendDto;
use super::auth::map_identity_error;
use super::error::{ApiError, ErrorBody};
use super::policy::RequireGlobalAdmin;
use crate::application::identity::Application as IdentityApplication;

/// 脱敏的 S3 配置态。
#[derive(Debug, Serialize, ToSchema)]
pub struct S3ConfigState {
    /// 是否已在启动配置中启用并通过校验。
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
    Ok(Json(match app.s3_config() {
        Some(view) => S3ConfigState {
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
            configured: false,
            config: None,
        },
    }))
}

/// 管理员显式测试 S3 契约（PUT/HEAD/Range GET/复制/multipart，并清理探针）。
#[utoipa::path(
    post,
    path = "/api/v1/config/s3/test-connection",
    tag = "config",
    responses(
        (status = 200, body = S3TestReportDto, description = "逐步测试结果（失败不泄露凭据）"),
        (status = 401, description = "未认证", body = ErrorBody),
        (status = 403, description = "权限不足（需全局 admin）", body = ErrorBody),
        (status = 409, description = "未配置 S3", body = ErrorBody),
    )
)]
pub(crate) async fn test_connection(
    State(app): State<IdentityApplication>,
    RequireGlobalAdmin(_auth): RequireGlobalAdmin,
) -> Result<Json<S3TestReportDto>, ApiError> {
    let report = app.test_s3().await.map_err(map_identity_error)?;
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
