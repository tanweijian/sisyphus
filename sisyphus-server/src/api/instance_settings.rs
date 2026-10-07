//! Global-administrator adapter for saved/effective instance settings.

use super::{
    auth::map_identity_error,
    error::{ApiError, ErrorBody, parse_body},
    policy::RequireGlobalAdmin,
};
use crate::identity::{Application, InstanceSettingsView};
use axum::{Json, body::Bytes, extract::State};
use serde::Serialize;
use sisyphus_store::{
    database::now_ms,
    instance_settings::{InstanceSettings, InstanceSettingsUpdate},
};
use utoipa::ToSchema;

/// Saved values and the current process snapshot, compared on every read.
#[derive(Debug, Serialize, ToSchema)]
pub struct InstanceSettingsResponse {
    /// Persisted settings that will be used on next startup.
    pub saved: InstanceSettings,
    /// Immutable product settings used in this process.
    pub effective: InstanceSettings,
    /// Whether any saved setting differs from the effective snapshot.
    pub restart_required: bool,
    /// Names of the fields whose saved values require a restart.
    pub pending_restart: Vec<String>,
}

impl From<InstanceSettingsView> for InstanceSettingsResponse {
    fn from(view: InstanceSettingsView) -> Self {
        Self {
            saved: view.saved,
            effective: view.effective,
            restart_required: !view.pending_restart.is_empty(),
            pending_restart: view
                .pending_restart
                .into_iter()
                .map(str::to_owned)
                .collect(),
        }
    }
}

/// Read the saved values and restart differences (global administrator only).
#[utoipa::path(get, path = "/api/v1/config/instance", tag = "config",
    responses((status = 200, body = InstanceSettingsResponse, description = "已保存值、当前生效值与待重启差异"),
        (status = 401, body = ErrorBody, description = "未认证"),
        (status = 403, body = ErrorBody, description = "需要全局管理员"))) ]
pub(crate) async fn get(
    State(app): State<Application>,
    RequireGlobalAdmin(_auth): RequireGlobalAdmin,
) -> Result<Json<InstanceSettingsResponse>, ApiError> {
    Ok(Json(
        app.instance_settings()
            .await
            .map_err(map_identity_error)?
            .into(),
    ))
}

/// Save submitted settings groups atomically with their audit; restart to apply changes.
#[utoipa::path(put, path = "/api/v1/config/instance", tag = "config", request_body = InstanceSettingsUpdate,
    responses((status = 200, body = InstanceSettingsResponse, description = "已保存；当前进程继续使用有效快照，重启生效"),
        (status = 401, body = ErrorBody, description = "未认证"),
        (status = 403, body = ErrorBody, description = "权限不足或 CSRF 拒绝"),
        (status = 422, body = ErrorBody, description = "提供完整的设置组，禁止未知字段；时长必须在有效范围内"))) ]
pub(crate) async fn put(
    State(app): State<Application>,
    RequireGlobalAdmin(auth): RequireGlobalAdmin,
    body: Bytes,
) -> Result<Json<InstanceSettingsResponse>, ApiError> {
    let settings: InstanceSettingsUpdate = parse_body(&body)?;
    Ok(Json(
        app.put_instance_settings(&auth.username, settings, now_ms())
            .await
            .map_err(map_identity_error)?
            .into(),
    ))
}
