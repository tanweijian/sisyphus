//! 产物 REST 端点（票 #74 / B5-T2，ADR-0004/0006/0007/0008）。
//!
//! 两个认证面（ADR-0007：产物走 HTTP 不走 gRPC 流）：
//!
//! - **Agent 面**（[`require_agent_auth`] 中间件，`/api/v1/agent/artifacts/…`）：
//!   `Authorization: Bearer sisa_…`（Agent token 族，与 gRPC 通道同一查行面
//!   [`AgentRepo::find_active_by_hash`]；非 Agent token 一律 401——PAT/会话
//!   不混入本面）。
//!   - 上传 `POST /agent/artifacts/{job_id}/{name}`：未配置 S3 时请求体即
//!     产物字节流式写盘。已配置 S3 时 409，改走直传。
//!   - 直传 `POST /agent/artifacts/{job_id}/{name}/upload-url`（票 #123）：
//!     仅任务上传声明内的名，签发临时 key 短期 PUT URL（不含长期凭据）。
//!   - 完成 `POST /agent/artifacts/{job_id}/{name}/complete`：流式 SHA-256
//!     核验临时对象，复制到从未签发写权限的最终 key 后 ready；完成前不可见。
//!   - 下载依赖 `GET /agent/artifacts/{job_id}/downloads/{source_job}/{name}`：
//!     `job_id` 为拉取任务自身行 id（由此定位构建）、`source_job` 为声明里
//!     的来源任务名（报错定位用）、`name` 为产物名。产物按 (build, name)
//!     寻址——**尚不存在**（来源任务未成功上传）时 404 附清晰报错，Agent
//!     侧据此任务失败（不静默等待）。S3 产物 302 到短期 GET URL。
//! - **用户面**（viewer 档，挂构建资源下）：构建产物列表（详情页产物区数据
//!   源）+ 本地下载字节流 / S3 短期 GET URL（302 Location）。
//!
//! 槽位语义（ADR-0008）：槽位占用到**产物上传完成**由时序保证——Agent 在
//! 步骤全部成功、缓存 save 之后、终态上报之前上传产物，Server 侧终态
//! （含 JobAck/JobStatus 的槽位释放判定）只认终态上报，故上传中任务不
//! 释放槽位。上传失败 Agent 上报任务失败（非静默）。

use axum::Json;
use axum::body::Body;
use axum::extract::{Extension, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::auth::bearer_token;
use super::builds::load_build;
use super::error::{ApiError, ErrorBody, ValidationIssue, parse_body};
use super::policy::{RequireAdmin, RequireViewer};
use crate::auth::{TokenFamily, token_family, token_hash};
use crate::transfer::Application as TransferApplication;
use sisyphus_store::artifacts::ArtifactBackend;
use sisyphus_store::artifacts::ArtifactMeta;
use sisyphus_store::artifacts::ArtifactState;
use sisyphus_store::artifacts::repository::ArtifactSetEntry;
use sisyphus_store::artifacts::repository::ArtifactSetRow;

/// Agent 面认证通过的上下文（中间件注入请求扩展）。
#[derive(Debug, Clone)]
pub struct AgentAuth {
    /// Agent 行 id（产物面归属校验：任务行 `agent_id` 须是本 Agent）。
    pub agent_id: i64,
}

// ---------------------------------------------------------------------------
// DTO
// ---------------------------------------------------------------------------

/// Agent 上传完成响应：落定的产物元数据（大小 + 校验和回执）。
#[derive(Debug, Serialize, ToSchema)]
pub struct ArtifactUploadedResponse {
    /// 产物名。
    pub name: String,
    /// 字节数。
    pub size: u64,
    /// SHA-256 校验和（十六进制小写）。
    pub sha256: String,
}

/// Agent 预签名上传 URL（仅临时对象，票 #123）。
#[derive(Debug, Serialize, ToSchema)]
pub struct ArtifactUploadUrlResponse {
    /// `single` 或 `multipart`。
    pub mode: ArtifactUploadMode,
    /// 单 PUT URL；multipart 时为空。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// multipart upload id；单 PUT 时为空。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upload_id: Option<String>,
    /// multipart 分片大小；单 PUT 时为空。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub part_size: Option<u64>,
    /// multipart 分片写 URL；单 PUT时为空数组。
    pub parts: Vec<ArtifactUploadPart>,
    /// 有效秒数。
    pub expires_in: i64,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
/// Agent 应采用的直传模式。
pub enum ArtifactUploadMode {
    /// 单个预签名 PUT。
    Single,
    /// S3 multipart 分片上传。
    Multipart,
}

#[derive(Debug, Serialize, ToSchema)]
/// 一个 multipart 分片的写许可。
pub struct ArtifactUploadPart {
    /// 从 1 开始的分片号。
    pub part_number: u32,
    /// 该分片专用的短期预签名 PUT URL。
    pub url: String,
}

#[derive(Debug, Deserialize, ToSchema)]
/// Agent 申请上传许可时报告的文件信息。
pub struct ArtifactUploadGrantRequest {
    /// Agent 在传输前报告的文件大小（空文件为 0）。
    pub size: u64,
}

/// 任务产物在传输前提交的完整文件大小清单。
#[derive(Debug, Deserialize, ToSchema)]
pub struct ArtifactPreflightRequest {
    /// 本次任务将上传的全部单文件声明。
    pub files: Vec<ArtifactPreflightFile>,
}

/// 一条待传输的单文件产物。
#[derive(Debug, Deserialize, ToSchema)]
pub struct ArtifactPreflightFile {
    /// 任务上传声明中的名称。
    pub name: String,
    /// 文件大小（字节）。
    pub size: u64,
}

#[derive(Debug, Deserialize, ToSchema)]
/// Agent 已上传分片的完成凭据。
pub struct ArtifactCompletedPart {
    /// 从 1 开始的分片号。
    pub part_number: u32,
    /// S3 UploadPart 响应的 ETag。
    pub etag: String,
}

/// Agent 完成上传：声明的大小与 SHA-256。
#[derive(Debug, Deserialize, ToSchema)]
pub struct ArtifactCompleteRequest {
    /// 字节数。
    pub size: u64,
    /// SHA-256 校验和（十六进制小写）。
    pub sha256: String,
    /// multipart grant 返回的 upload id。
    #[serde(default)]
    pub upload_id: Option<String>,
    /// Agent 上传成功的有序分片 ETag。
    #[serde(default)]
    pub parts: Vec<ArtifactCompletedPart>,
}

/// 预签名有效期（秒）：上传 PUT 与用户 GET 同为 5 分钟。
const PRESIGN_SECS: i64 = 5 * 60;

/// 产物条目（构建产物列表）。
#[derive(Debug, Serialize, ToSchema)]
pub struct ArtifactDto {
    /// 产物名（任务级声明的上传名）。
    pub name: String,
    /// 字节数。
    pub size: u64,
    /// SHA-256 校验和（十六进制小写）。
    pub sha256: String,
    /// 上传时刻（Unix 毫秒；重跑同名再传刷新）。
    pub created_at: i64,
    /// 正文字节所在后端（历史单文件为 `local`）。
    pub backend: ArtifactBackendDto,
    /// 上传任务行；旧数据未记录时为空。
    pub job_id: Option<i64>,
    /// 上传任务 attempt；旧数据未记录时为空。
    pub attempt: Option<i32>,
    /// 正文字节状态（`ready` / `missing` / `unavailable`；pending 不出现）。
    pub state: ArtifactStateDto,
}

/// Agent 提交的一份目录产物清单。
#[derive(Debug, Deserialize, ToSchema)]
pub struct ArtifactSetRequest {
    /// 上传声明中的产物名。
    pub name: String,
    /// 完整清单（空目录允许空清单）。
    pub entries: Vec<ArtifactSetInput>,
}

/// 一个普通文件或目录的声明信息。
#[derive(Debug, Deserialize, ToSchema)]
pub struct ArtifactSetInput {
    /// 目录相对路径。
    pub path: String,
    /// file 或 directory。
    pub kind: sisyphus_store::artifacts::repository::ArtifactEntryKind,
    /// 文件大小；目录为零。
    pub size: u64,
    /// 文件 SHA-256；目录为空。
    pub sha256: String,
    /// Unix 可执行位。
    pub executable: bool,
}

/// 目录清单条目及当前可用状态。
#[derive(Debug, Serialize, ToSchema)]
pub struct ArtifactSetEntryDto {
    /// 清单信息。
    #[serde(flatten)]
    pub entry: ArtifactSetEntry,
    /// 正文是否可读；目录没有正文字节，始终 ready。
    pub state: ArtifactStateDto,
}

/// 集合与完整清单。
#[derive(Debug, Serialize, ToSchema)]
pub struct ArtifactSetResponse {
    /// 发布元数据。
    pub set: ArtifactSetRow,
    /// 按路径排序的完整清单。
    pub entries: Vec<ArtifactSetEntryDto>,
    /// 全部文件的聚合可用状态。
    pub availability: ArtifactStateDto,
}

/// 构建内已发布的目录产物列表。
#[derive(Debug, Serialize, ToSchema)]
pub struct ArtifactSetsResponse {
    /// 包含历史 attempt 的集合。
    pub items: Vec<ArtifactSetResponse>,
}

/// 为获派任务创建或复用不可变的目录产物清单。
#[utoipa::path(post, path = "/api/v1/agent/artifacts/{job_id}/sets", tag = "artifacts",
    params(("job_id" = i64, Path, description = "获派任务 ID")), request_body = ArtifactSetRequest,
    responses((status = 200, description = "清单与私有文件名", body = ArtifactSetResponse),
        (status = 404, description = "任务不存在", body = ErrorBody),
        (status = 422, description = "声明或清单非法", body = ErrorBody)))]
pub(crate) async fn agent_create_set(
    State(state): State<TransferApplication>,
    Extension(agent): Extension<AgentAuth>,
    Path(job_id): Path<i64>,
    body: axum::body::Bytes,
) -> Result<Json<ArtifactSetResponse>, ApiError> {
    let job = load_own_job(&state, &agent, job_id).await?;
    let req: ArtifactSetRequest = parse_body(&body)?;
    validate_name(&req.name)?;
    let input = req
        .entries
        .into_iter()
        .map(|entry| crate::transfer::SetEntryInput {
            path: entry.path,
            kind: entry.kind,
            size: entry.size,
            sha256: entry.sha256,
            executable: entry.executable,
        })
        .collect::<Vec<_>>();
    let (set, entries) = state.declare_artifact_set(&job, &req.name, &input).await?;
    Ok(Json(set_response(&state, set, entries).await?))
}

/// 核验清单所有文件后原子发布整个集合。
#[utoipa::path(post, path = "/api/v1/agent/artifacts/{job_id}/sets/{set_id}/publish", tag = "artifacts",
    params(("job_id" = i64, Path, description = "获派任务 ID"), ("set_id" = i64, Path, description = "集合 ID")),
    responses((status = 201, description = "完整发布"), (status = 200, description = "幂等发布"),
        (status = 404, description = "集合不存在", body = ErrorBody),
        (status = 409, description = "清单尚未完整", body = ErrorBody)))]
pub(crate) async fn agent_publish_set(
    State(state): State<TransferApplication>,
    Extension(agent): Extension<AgentAuth>,
    Path((job_id, set_id)): Path<(i64, i64)>,
) -> Result<StatusCode, ApiError> {
    let job = load_own_job(&state, &agent, job_id).await?;
    Ok(if state.publish_artifact_set(&job, set_id).await? {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    })
}

/// 构建详情的完整目录产物及文件可用状态。
#[utoipa::path(get, path = "/api/v1/projects/{name}/pipelines/{pipeline}/builds/{number}/artifact-sets", tag = "artifacts",
    params(("name" = String, Path, description = "项目"), ("pipeline" = String, Path, description = "流水线"),
        ("number" = i64, Path, description = "构建号")),
    responses((status = 200, description = "已发布目录集合", body = ArtifactSetsResponse),
        (status = 403, description = "权限不足", body = ErrorBody), (status = 404, description = "构建不存在", body = ErrorBody)))]
pub(crate) async fn list_sets(
    State(state): State<TransferApplication>,
    RequireViewer(access): RequireViewer,
    Path((_project, pipeline, number)): Path<(String, String, i64)>,
) -> Result<Json<ArtifactSetsResponse>, ApiError> {
    let build = load_build(&state, &access.project.id, &pipeline, number).await?;
    let mut items = Vec::new();
    for set in state.list_sets(build.id).await? {
        let entries = state.set_entries(set.id).await?;
        items.push(set_response(&state, set, entries).await?);
    }
    Ok(Json(ArtifactSetsResponse { items }))
}

/// 删除整个 ready 产物集。删除先持久化任务并立即从列表/下载面隐藏，正文
/// 由后台幂等清理；排队或运行中的构建拒绝清理。
#[utoipa::path(
    delete,
    path = "/api/v1/projects/{name}/pipelines/{pipeline}/builds/{number}/artifact-sets/{set_id}",
    tag = "artifacts",
    responses(
        (status = 202, description = "已进入异步删除", body = sisyphus_store::artifacts::deletions::DeletionJob),
        (status = 403, description = "需项目 admin 档", body = ErrorBody),
        (status = 404, description = "构建或产物集不存在", body = ErrorBody),
        (status = 409, description = "排队/运行中的构建不可清理", body = ErrorBody),
    )
)]
pub(crate) async fn delete_set(
    State(state): State<TransferApplication>,
    RequireAdmin(access): RequireAdmin,
    Path((_project, pipeline, number, set_id)): Path<(String, String, i64, i64)>,
) -> Result<
    (
        StatusCode,
        Json<sisyphus_store::artifacts::deletions::DeletionJob>,
    ),
    ApiError,
> {
    let build = load_build(&state, &access.project.id, &pipeline, number).await?;
    let job = state
        .delete_artifact_set(access.project.id, &build, number, set_id, &access.operator)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(job)))
}

/// 清单文件的精确相对路径查询。
#[derive(Debug, Deserialize)]
pub struct SetFileQuery {
    /// 不进行模糊或前缀匹配的相对路径。
    pub path: String,
}

/// 项目授权后下载 ready 集合内的单个文件。
#[utoipa::path(get, path = "/api/v1/projects/{name}/pipelines/{pipeline}/builds/{number}/artifact-sets/{set_id}/file", tag = "artifacts",
    params(("name" = String, Path, description = "项目"), ("pipeline" = String, Path, description = "流水线"),
        ("number" = i64, Path, description = "构建号"), ("set_id" = i64, Path, description = "集合 ID"),
        ("path" = String, Query, description = "清单相对路径")),
    responses((status = 200, description = "本地文件流", content_type = "application/octet-stream"),
        (status = 302, description = "S3 短期 GET URL"), (status = 403, description = "权限不足", body = ErrorBody),
        (status = 404, description = "文件不存在", body = ErrorBody), (status = 409, description = "正文不可用", body = ErrorBody)))]
pub(crate) async fn download_set_file(
    State(state): State<TransferApplication>,
    RequireViewer(access): RequireViewer,
    Path((_project, pipeline, number, set_id)): Path<(String, String, i64, i64)>,
    Query(query): Query<SetFileQuery>,
) -> Result<Response, ApiError> {
    let build = load_build(&state, &access.project.id, &pipeline, number).await?;
    let meta = state
        .artifact_set_file(build.id, set_id, &query.path)
        .await?;
    artifact_response(&state, meta).await
}

/// 产物正文字节后端。
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ArtifactBackendDto {
    /// Server 本地数据目录。
    Local,
    /// S3 兼容对象存储。
    S3,
}

impl From<ArtifactBackend> for ArtifactBackendDto {
    fn from(value: ArtifactBackend) -> Self {
        match value {
            ArtifactBackend::Local => Self::Local,
            ArtifactBackend::S3 => Self::S3,
        }
    }
}

/// 产物正文可用状态。
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ArtifactStateDto {
    /// 正文可用。
    Ready,
    /// 元数据存在但正文缺失。
    Missing,
    /// S3 后端未配置，历史对象不可用。
    Unavailable,
}

impl From<ArtifactState> for ArtifactStateDto {
    fn from(value: ArtifactState) -> Self {
        match value {
            ArtifactState::Ready => Self::Ready,
            ArtifactState::Missing => Self::Missing,
            ArtifactState::Pending => Self::Missing, // 列表已过滤；防御性兜底
        }
    }
}

/// 构建产物列表响应。
#[derive(Debug, Serialize, ToSchema)]
pub struct BuildArtifactsResponse {
    /// 构建全部产物（按名排序）。
    pub items: Vec<ArtifactDto>,
}

// ---------------------------------------------------------------------------
// Agent 面认证中间件
// ---------------------------------------------------------------------------

/// Agent token 认证中间件（产物 Agent 面）：Bearer `sisa_…` → 哈希查
/// agents 表（未停用）→ 注入 [`AgentAuth`]；缺失/非 Agent 族/停用/查无
/// 一律 401 统一 JSON 形态。PAT（`sis_`）与 cookie 会话是用户面凭据，
/// 在本面恒 401（两族不混用，ADR-0014）。
pub(crate) async fn require_agent_auth(
    State(state): State<TransferApplication>,
    mut req: Request,
    next: Next,
) -> Response {
    // 仅 Bearer 面（Agent 无 cookie 语义）；其它 scheme / 缺头 401。
    let Some(token) = bearer_token(req.headers()) else {
        return ApiError::unauthorized().into_response();
    };
    if token_family(&token) != Some(TokenFamily::Agent) {
        return ApiError::unauthorized().into_response();
    }
    let hash = token_hash(&token);
    let agent = match state.agent_by_hash(&hash).await {
        Ok(Some(agent)) => agent,
        Ok(None) => return ApiError::unauthorized().into_response(),
        Err(e) => return ApiError::internal("agent token lookup", &e).into_response(),
    };
    req.extensions_mut()
        .insert(AgentAuth { agent_id: agent.id });
    next.run(req).await
}

// ---------------------------------------------------------------------------
// Agent 面端点
// ---------------------------------------------------------------------------

/// 在开始传输任务的第一件产物前，校验完整清单的单文件与合计限额。
#[utoipa::path(
    post,
    path = "/api/v1/agent/artifacts/{job_id}/preflight",
    tag = "artifacts",
    request_body = ArtifactPreflightRequest,
    params(("job_id" = i64, Path, description = "上传任务自身行 id")),
    responses(
        (status = 204, description = "整任务清单已通过限额校验"),
        (status = 401, description = "未认证", body = ErrorBody),
        (status = 404, description = "任务行不存在", body = ErrorBody),
        (status = 422, description = "未声明产物或传输限额超出", body = ErrorBody),
    )
)]
pub(crate) async fn agent_preflight(
    State(state): State<TransferApplication>,
    Extension(agent): Extension<AgentAuth>,
    Path(job_id): Path<i64>,
    body: axum::body::Bytes,
) -> Result<StatusCode, ApiError> {
    let job = load_own_job(&state, &agent, job_id).await?;
    if !state.requires_artifact_preflight(&job).await? {
        return Ok(StatusCode::NO_CONTENT);
    }
    let request: ArtifactPreflightRequest = parse_body(&body)?;
    let files = request
        .files
        .into_iter()
        .map(|file| (file.name, file.size))
        .collect::<Vec<_>>();
    state.check_artifact_preflight(&job, &files).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Agent 产物上传（agent token 鉴权，票 #74 / ADR-0007）：请求体即产物
/// 字节（流式写盘，不整读内存），落定后记元数据行，返回大小 + 校验和。
#[utoipa::path(
    post,
    path = "/api/v1/agent/artifacts/{job_id}/{name}",
    tag = "artifacts",
    request_body(content = Vec<u8>, content_type = "application/octet-stream",
        description = "产物字节流（chunked/流式，服务端不设 v1 体积上限）"),
    params(
        ("job_id" = i64, Path, description = "上传任务自身行 id（JobSpec.job_id 同源）"),
        ("name" = String, Path, description = "产物名（任务级声明；不得含路径分隔符）"),
    ),
    responses(
        (status = 201, description = "已落盘并记元数据", body = ArtifactUploadedResponse),
        (status = 401, description = "未认证（仅 Agent token `sisa_` 族可用；PAT/会话 401）", body = ErrorBody),
        (status = 404, description = "任务行不存在", body = ErrorBody),
        (status = 422, description = "产物名非法（空/含路径分隔符/超长）", body = ErrorBody),
    )
)]
pub(crate) async fn agent_upload(
    State(state): State<TransferApplication>,
    Extension(agent): Extension<AgentAuth>,
    Path((job_id, name)): Path<(i64, String)>,
    body: Body,
) -> Result<(StatusCode, Json<ArtifactUploadedResponse>), ApiError> {
    validate_name(&name)?;
    let job = load_own_job(&state, &agent, job_id).await?;
    let stream = body
        .into_data_stream()
        .map(|r| r.map(|b| b.to_vec()).map_err(std::io::Error::other))
        .boxed();
    let meta = state.upload_job_artifact(&job, &name, stream).await?;
    Ok((
        StatusCode::CREATED,
        Json(ArtifactUploadedResponse {
            name: meta.name,
            size: meta.size,
            sha256: meta.sha256,
        }),
    ))
}

/// Agent 申请单文件临时对象 PUT URL（票 #123）：仅任务上传声明内的名，
/// 不接触长期凭据；最终 key 从不签发写权限。
#[utoipa::path(
    post,
    path = "/api/v1/agent/artifacts/{job_id}/{name}/upload-url",
    tag = "artifacts",
    request_body = ArtifactUploadGrantRequest,
    params(
        ("job_id" = i64, Path, description = "上传任务自身行 id"),
        ("name" = String, Path, description = "产物名（须在任务上传声明内）"),
    ),
    responses(
        (status = 200, description = "短期 PUT URL", body = ArtifactUploadUrlResponse),
        (status = 401, description = "未认证", body = ErrorBody),
        (status = 404, description = "任务行不存在", body = ErrorBody),
        (status = 409, description = "未配置 S3", body = ErrorBody),
        (status = 422, description = "产物名非法或不在上传声明内", body = ErrorBody),
    )
)]
pub(crate) async fn agent_upload_url(
    State(state): State<TransferApplication>,
    Extension(agent): Extension<AgentAuth>,
    Path((job_id, name)): Path<(i64, String)>,
    body: axum::body::Bytes,
) -> Result<Json<ArtifactUploadUrlResponse>, ApiError> {
    validate_name(&name)?;
    let job = load_own_job(&state, &agent, job_id).await?;
    let _guard = state
        .prepare_artifact_s3(&job, "未配置 S3，无法签发直传 URL")
        .await?;
    state.ensure_declared_upload(&job, &name).await?;
    state.ensure_no_set_collision(&job, &name).await?;
    let request: ArtifactUploadGrantRequest = parse_body(&body)?;
    let grant = state.grant_job_artifact(&job, &name, request.size).await?;
    Ok(Json(upload_grant_response(grant)))
}
/// Agent 提交清单：流式核验临时对象 SHA-256，复制到最终 key 后 ready。
#[utoipa::path(
    post,
    path = "/api/v1/agent/artifacts/{job_id}/{name}/complete",
    tag = "artifacts",
    request_body = ArtifactCompleteRequest,
    params(
        ("job_id" = i64, Path, description = "上传任务自身行 id"),
        ("name" = String, Path, description = "产物名"),
    ),
    responses(
        (status = 201, description = "已固化为 ready", body = ArtifactUploadedResponse),
        (status = 200, description = "已 ready，幂等", body = ArtifactUploadedResponse),
        (status = 401, description = "未认证", body = ErrorBody),
        (status = 404, description = "任务行不存在", body = ErrorBody),
        (status = 409, description = "未配置 S3", body = ErrorBody),
        (status = 422, description = "校验失败", body = ErrorBody),
    )
)]
pub(crate) async fn agent_complete(
    State(state): State<TransferApplication>,
    Extension(agent): Extension<AgentAuth>,
    Path((job_id, name)): Path<(i64, String)>,
    body: axum::body::Bytes,
) -> Result<(StatusCode, Json<ArtifactUploadedResponse>), ApiError> {
    validate_name(&name)?;
    let job = load_own_job(&state, &agent, job_id).await?;
    let _guard = state
        .prepare_artifact_s3(&job, "未配置 S3，无法完成直传")
        .await?;
    let req: ArtifactCompleteRequest = parse_body(&body)?;
    let sha = req.sha256.to_ascii_lowercase();
    let parts = req
        .parts
        .iter()
        .map(|part| (part.part_number, part.etag.clone()))
        .collect::<Vec<_>>();
    let (meta, published) = state
        .complete_job_artifact(
            &job,
            &name,
            CompleteUpload {
                size: req.size,
                sha256: &sha,
                upload_id: req.upload_id.as_deref(),
                parts: &parts,
            },
        )
        .await?;
    Ok((
        if published {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        Json(ArtifactUploadedResponse {
            name: meta.name,
            size: meta.size,
            sha256: meta.sha256,
        }),
    ))
}
/// Agent 依赖产物下载（agent token 鉴权，票 #74）：拉取本次构建内其它
/// 任务的产物。`job_id` 定位构建，`source_job`/`name` 定位产物（声明的
/// 来源任务名用于报错定位）。产物尚不存在 → 404 附清晰报错。
#[utoipa::path(
    get,
    path = "/api/v1/agent/artifacts/{job_id}/downloads/{source_job}/{name}",
    tag = "artifacts",
    params(
        ("job_id" = i64, Path, description = "拉取任务自身行 id（由此定位构建）"),
        ("source_job" = String, Path, description = "声明的来源任务名（报错定位用）"),
        ("name" = String, Path, description = "产物名"),
    ),
    responses(
        (status = 200, description = "本地产物字节流（响应头 Content-Length + X-Sisyphus-Sha256）", content_type = "application/octet-stream"),
        (status = 302, description = "S3 产物：Location 为短期 GET URL"),
        (status = 401, description = "未认证（仅 Agent token `sisa_` 族可用）", body = ErrorBody),
        (status = 404, description = "任务不存在 / 来源任务不存在 / 依赖产物尚不存在（未上传）", body = ErrorBody),
        (status = 409, description = "产物元数据存在但正文缺失或后端尚不可用", body = ErrorBody),
    )
)]
pub(crate) async fn agent_download(
    State(state): State<TransferApplication>,
    Extension(agent): Extension<AgentAuth>,
    Path((job_id, source_job, name)): Path<(i64, String, String)>,
) -> Result<Response, ApiError> {
    let job = load_own_job(&state, &agent, job_id).await?;
    match state.artifact_dependency(&job, &source_job, &name).await? {
        crate::transfer::Dependency::Set(set, entries) => {
            Ok(Json(set_response(&state, set, entries).await?).into_response())
        }
        crate::transfer::Dependency::File(meta) => artifact_response(&state, meta).await,
    }
}

// ---------------------------------------------------------------------------
// 用户面端点（viewer 档）
// ---------------------------------------------------------------------------

/// 构建产物列表（viewer 档，票 #74）：构建详情页产物区数据源。
#[utoipa::path(
    get,
    path = "/api/v1/projects/{name}/pipelines/{pipeline}/builds/{number}/artifacts",
    tag = "artifacts",
    params(
        ("name" = String, Path, description = "项目名"),
        ("pipeline" = String, Path, description = "pipeline 名"),
        ("number" = i64, Path, description = "构建号"),
    ),
    responses(
        (status = 200, description = "构建全部产物（按名排序）", body = BuildArtifactsResponse),
        (status = 401, description = "未认证", body = ErrorBody),
        (status = 403, description = "权限不足（需 viewer 档）", body = ErrorBody),
        (status = 404, description = "项目不存在/不可见，或构建号不存在", body = ErrorBody),
    )
)]
pub(crate) async fn list(
    State(state): State<TransferApplication>,
    RequireViewer(access): RequireViewer,
    Path((_project, pipeline, number)): Path<(String, String, i64)>,
) -> Result<Json<BuildArtifactsResponse>, ApiError> {
    let build = load_build(&state, &access.project.id, &pipeline, number).await?;
    let entries = state.visible_artifacts(build.id).await?;
    let mut items = Vec::with_capacity(entries.len());
    for entry in entries {
        let state_dto = dto_state(&state, &entry.meta);
        items.push(ArtifactDto {
            name: entry.meta.name,
            size: entry.meta.size,
            sha256: entry.meta.sha256,
            created_at: entry.created_at,
            backend: entry.meta.backend.into(),
            job_id: entry.meta.job_id,
            attempt: entry.meta.attempt,
            state: state_dto,
        });
    }
    Ok(Json(BuildArtifactsResponse { items }))
}

/// 单产物下载（viewer 档，票 #74）：流式响应，响应头带大小
/// （Content-Length）与校验和（X-Sisyphus-Sha256）。
#[utoipa::path(
    get,
    path = "/api/v1/projects/{name}/pipelines/{pipeline}/builds/{number}/artifacts/{artifact}",
    tag = "artifacts",
    params(
        ("name" = String, Path, description = "项目名"),
        ("pipeline" = String, Path, description = "pipeline 名"),
        ("number" = i64, Path, description = "构建号"),
        ("artifact" = String, Path, description = "产物名"),
    ),
    responses(
        (status = 200, description = "本地产物字节流（Content-Length = 大小，X-Sisyphus-Sha256 = 校验和）", content_type = "application/octet-stream"),
        (status = 302, description = "S3 产物：Location 为短期 GET URL"),
        (status = 401, description = "未认证", body = ErrorBody),
        (status = 403, description = "权限不足（需 viewer 档）", body = ErrorBody),
        (status = 404, description = "项目不存在/不可见，构建号或产物不存在", body = ErrorBody),
        (status = 409, description = "产物元数据存在但正文缺失或后端尚不可用", body = ErrorBody),
    )
)]
pub(crate) async fn download(
    State(state): State<TransferApplication>,
    RequireViewer(access): RequireViewer,
    Path((_project, pipeline, number, artifact)): Path<(String, String, i64, String)>,
) -> Result<Response, ApiError> {
    let build = load_build(&state, &access.project.id, &pipeline, number).await?;
    if artifact.starts_with(".set-") {
        return Err(ApiError::resource_not_found("产物不存在"));
    }
    let meta = state.artifact_by_name(build.id, &artifact).await?;
    artifact_response(&state, meta).await
}

// ---------------------------------------------------------------------------
// 组装辅助
// ---------------------------------------------------------------------------

/// 取任务行并校验归属：行存在且 `agent_id` 是认证 Agent（产物面只许
/// 写/读自己承接的任务——他人任务 404 同形，不泄存在性）。
async fn load_own_job(
    state: &TransferApplication,
    agent: &AgentAuth,
    job_id: i64,
) -> Result<sisyphus_store::execution::JobRow, ApiError> {
    let job = state
        .agent_job(agent.agent_id, job_id)
        .await?
        .ok_or_else(|| ApiError::resource_not_found(format!("任务 {job_id} 不存在")))?;
    Ok(job)
}

async fn set_response(
    state: &TransferApplication,
    set: ArtifactSetRow,
    entries: Vec<ArtifactSetEntry>,
) -> Result<ArtifactSetResponse, ApiError> {
    let (items, availability) = state.observe_artifact_set(&set, entries).await?;
    Ok(ArtifactSetResponse {
        set,
        entries: items
            .into_iter()
            .map(|(entry, state)| ArtifactSetEntryDto {
                entry,
                state: state.into(),
            })
            .collect(),
        availability: availability.into(),
    })
}

/// 同构建内的获派 Agent 下载完整发布集合的单个清单文件。
#[utoipa::path(get, path = "/api/v1/agent/artifacts/{job_id}/sets/{set_id}/file", tag = "artifacts",
    params(("job_id" = i64, Path, description = "消费任务 ID"), ("set_id" = i64, Path, description = "集合 ID"),
        ("path" = String, Query, description = "清单相对路径")),
    responses((status = 200, description = "文件流", content_type = "application/octet-stream"),
        (status = 302, description = "短期 GET URL"), (status = 404, description = "集合或文件不存在", body = ErrorBody),
        (status = 409, description = "正文不可用", body = ErrorBody)))]
pub(crate) async fn agent_set_file(
    State(state): State<TransferApplication>,
    Extension(agent): Extension<AgentAuth>,
    Path((job_id, set_id)): Path<(i64, i64)>,
    Query(query): Query<SetFileQuery>,
) -> Result<Response, ApiError> {
    let job = load_own_job(&state, &agent, job_id).await?;
    let meta = state
        .agent_artifact_set_file(&job, set_id, &query.path)
        .await?;
    artifact_response(&state, meta).await
}

pub(crate) fn upload_grant_response(grant: UploadGrant) -> ArtifactUploadUrlResponse {
    match grant {
        UploadGrant::Single(url) => ArtifactUploadUrlResponse {
            mode: ArtifactUploadMode::Single,
            url: Some(url),
            upload_id: None,
            part_size: None,
            parts: vec![],
            expires_in: PRESIGN_SECS,
        },
        UploadGrant::Multipart {
            upload_id,
            part_size,
            parts,
        } => ArtifactUploadUrlResponse {
            mode: ArtifactUploadMode::Multipart,
            url: None,
            upload_id: Some(upload_id),
            part_size: Some(part_size),
            parts: parts
                .into_iter()
                .map(|(part_number, url)| ArtifactUploadPart { part_number, url })
                .collect(),
            expires_in: PRESIGN_SECS,
        },
    }
}

fn dto_state(state: &TransferApplication, meta: &ArtifactMeta) -> ArtifactStateDto {
    state.artifact_availability(meta).into()
}

/// 产物名校验（与 store 层同规则）：非法 422（不静默放宽）。
fn validate_name(name: &str) -> Result<(), ApiError> {
    sisyphus_store::artifacts::validate_artifact_name(name).map_err(|e| {
        ApiError::validation(
            "产物名非法",
            vec![ValidationIssue {
                path: "name".into(),
                message: e.to_string(),
            }],
        )
    })
}

/// 打开字节流并组装下载响应（Agent 面 / 用户面共用）：流式 body +
/// Content-Length（大小）+ X-Sisyphus-Sha256（校验和）+ 附件文件名。
async fn artifact_response(
    state: &TransferApplication,
    meta: ArtifactMeta,
) -> Result<Response, ApiError> {
    let stream = match state.open_artifact(&meta, PRESIGN_SECS).await? {
        ArtifactDownload::Redirect(url) => {
            let mut headers = HeaderMap::new();
            headers.insert(
                header::LOCATION,
                url.parse().expect("预签名 URL 为合法头值"),
            );
            headers.insert(
                header::HeaderName::from_static("x-sisyphus-sha256"),
                meta.sha256.parse().expect("sha256 hex 为合法头值"),
            );
            return Ok((StatusCode::FOUND, headers).into_response());
        }
        ArtifactDownload::Local(stream) => stream,
    };
    let body = Body::from_stream(stream.map(|r| r.map(axum::body::Bytes::from)));
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_LENGTH,
        meta.size.to_string().parse().expect("长度为合法头值"),
    );
    headers.insert(
        header::HeaderName::from_static("x-sisyphus-sha256"),
        meta.sha256.parse().expect("sha256 hex 为合法头值"),
    );
    // 文件名仅 ASCII 安全字符子集（已过名校验）；attachment 触发浏览器下载。
    headers.insert(
        header::CONTENT_DISPOSITION,
        format!("attachment; filename=\"{}\"", meta.name)
            .parse()
            .expect("产物名为合法头值（无控制字符/引号外字符）"),
    );
    Ok((StatusCode::OK, headers, body).into_response())
}

use sisyphus_store::artifacts::publication::{ArtifactDownload, CompleteUpload, UploadGrant};

impl From<crate::transfer::Availability> for ArtifactStateDto {
    fn from(value: crate::transfer::Availability) -> Self {
        match value {
            crate::transfer::Availability::Ready => Self::Ready,
            crate::transfer::Availability::Missing => Self::Missing,
            crate::transfer::Availability::Unavailable => Self::Unavailable,
        }
    }
}
