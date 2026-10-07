//! Global administrator adapter for restart-bound artifact transfer settings.
use super::{
    auth::map_identity_error,
    error::{ApiError, ErrorBody, parse_body},
    policy::RequireGlobalAdmin,
};
use crate::identity::{Application, ArtifactTransferSettingsView};
use axum::{Json, body::Bytes, extract::State};
use serde::Serialize;
use sisyphus_store::{database::now_ms, instance_settings::ArtifactTransferLimits};
use utoipa::ToSchema;

/// Artifact settings saved for the next startup and used by this process.
#[derive(Debug, Serialize, ToSchema)]
pub struct ArtifactTransferSettingsResponse {
    /// Persisted values; all six values are measured in bytes.
    pub saved: ArtifactTransferLimits,
    /// Immutable values used for actual artifact uploads and S3 copies.
    pub effective: ArtifactTransferLimits,
    /// Whether a restart is needed to apply any saved value.
    pub restart_required: bool,
    /// Field names whose saved values differ from the process snapshot.
    pub pending_restart: Vec<String>,
}

impl From<ArtifactTransferSettingsView> for ArtifactTransferSettingsResponse {
    fn from(view: ArtifactTransferSettingsView) -> Self {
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

/// Read saved and effective artifact transfer settings.
#[utoipa::path(get, path = "/api/v1/config/artifact-transfer", tag = "config",
    responses((status = 200, body = ArtifactTransferSettingsResponse),
        (status = 401, body = ErrorBody), (status = 403, body = ErrorBody)))]
pub(crate) async fn get(
    State(app): State<Application>,
    RequireGlobalAdmin(_auth): RequireGlobalAdmin,
) -> Result<Json<ArtifactTransferSettingsResponse>, ApiError> {
    Ok(Json(
        app.artifact_transfer_settings()
            .await
            .map_err(map_identity_error)?
            .into(),
    ))
}

/// Save the complete artifact group atomically; the process snapshot stays fixed.
#[utoipa::path(put, path = "/api/v1/config/artifact-transfer", tag = "config", request_body = ArtifactTransferLimits,
    responses((status = 200, body = ArtifactTransferSettingsResponse, description = "保存后重启生效；其他设置组不变"),
        (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
        (status = 422, body = ErrorBody, description = "六个整数字节字段必填；单文件不超过单任务；S3 请求不超过 5 GiB、分片至少 5 MiB、单文件不超过 5 TiB")))]
pub(crate) async fn put(
    State(app): State<Application>,
    RequireGlobalAdmin(auth): RequireGlobalAdmin,
    body: Bytes,
) -> Result<Json<ArtifactTransferSettingsResponse>, ApiError> {
    let limits = parse_body(&body)?;
    Ok(Json(
        app.put_artifact_transfer_settings(&auth.username, limits, now_ms())
            .await
            .map_err(map_identity_error)?
            .into(),
    ))
}
