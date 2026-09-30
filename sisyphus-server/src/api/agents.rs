//! Agent 注册面端点（票 B2c-T3/T4、B3-T2，ADR-0008 最小注册面 + Spec B3 §7）：
//! 全局 admin 专属（除注册码兑 token 的公开端点）。
//!
//! - **建条目**（`POST /agents`）：签发 per-Agent token（`sisa_` 族，复用
//!   B2b token 基座：SHA-256 落库、明文只在创建响应出现一次）+ 一次性
//!   注册码（明文只在创建响应出现一次，库里只存哈希；ADR-0010 一次性 +
//!   24h 有效期，建条目即签）。
//! - **注册码兑 token**（`POST /agent/register`，**公开**——Agent 凭注册码
//!   换长期 token，票 #57）：校验注册码（哈希匹配 404 / 一次性未用 409 /
//!   短有效期 403 / Agent 未停用 403）→ 签发新 token 换旧（旧明文不可
//!   找回，「换」由重新签发兑现）+ 注册码置已用。
//! - **列表 / 详情**：在线状态 / 系统与自定义标签 / 槽位数 / 磁盘占用
//!   （ADR-0019：卷级/缓存/工作区采样，随心跳上报入库）。详情含槽位占用
//!   现状（在途任务数，ADR-0008 中心化计数）。
//! - **启停 / 编辑**（`PATCH /agents/{name}`）：停用即踢线（认证面与在线
//!   面一律不命中——下一连接/下一帧即拒）；改 `max_concurrency` /
//!   `custom_labels`。
//!
//! 权限：管理面全局 admin（[`super::policy::RequireGlobalAdmin`]）——Agent
//! 是全局资源，管理面不按项目分域（与用户管理同档）。系统标签不可手编：
//! 由注册/心跳上报（gRPC 面），本模块只读不回写。
//!
//! 审计（ADR-0015）：Agent 建立 + 注册码签发（`agent_created`）、注册码兑
//! token（`agent_registered`，actor 记 Agent 名）、停用即吊销 token
//! （`agent_disabled`）、启用恢复（`agent_enabled`）——detail 记构建机名，
//! token/注册码值永不落审计（与 PAT 同纪律）。

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Extension, Path};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use sisyphus_proto::agent::{
    CacheCommand, CacheDeleteRequest as PCacheDelete, CacheListRequest,
    WorkspaceCleanRequest as PWorkspaceClean, WorkspaceCommand, WorkspaceListRequest,
    cache_command::Kind as CacheKind, channel_message::Kind,
    workspace_command::Kind as WorkspaceKind,
};
use utoipa::ToSchema;

use super::error::{ApiError, ErrorBody, ValidationIssue, parse_body};
use super::policy::RequireGlobalAdmin;
use crate::application::agents::{
    Application as AgentApplication, CreateInput, Error as AgentError, PatchInput, RegisterInput,
};
use crate::application::agents::{AwaitError, AwaitKind};
use sisyphus_store::agents::sqlite::AgentRow;
use sisyphus_store::agents::sqlite::VolumeUsage;
use sisyphus_store::database::StoreError;
use sisyphus_store::database::now_ms;

/// 建 Agent 条目请求体（全局 admin）。
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateAgentRequest {
    /// 构建机名（唯一；1-64 位字母数字或 `_ . -`，trim 后生效——名会进
    /// URL 路径 `/agents/{name}`）。
    pub name: String,
    /// 自定义标签（key=value 字符串数组，可空/省略 = 空集；管理员可编辑，
    /// 匹配与系统标签取并集做 AND 全集语义）。
    #[serde(default)]
    pub custom_labels: Option<Vec<String>>,
    /// 并发槽位数（默认 1；>= 1）。
    #[serde(default)]
    pub max_concurrency: Option<i32>,
}

/// 启停 / 编辑请求体（全局 admin）：字段均可选，只更新出现者。
#[derive(Debug, Deserialize, ToSchema)]
pub struct PatchAgentRequest {
    /// 停用（true）即踢线：认证面与在线面即刻不命中，运行中任务处置归
    /// sched（B2c-T4）；false = 启用恢复。
    #[serde(default)]
    pub disabled: Option<bool>,
    /// 并发槽位数（>= 1）。
    #[serde(default)]
    pub max_concurrency: Option<i32>,
    /// 自定义标签整组替换（key=value 字符串数组）。
    #[serde(default)]
    pub custom_labels: Option<Vec<String>>,
}

/// Agent 管理视图（无 token/注册码值形态——明文只在创建响应出现一次）。
#[derive(Debug, Serialize, ToSchema)]
pub struct AgentResponse {
    /// 构建机名（唯一）。
    pub name: String,
    /// 在线状态（心跳 15s 收、45s 无心跳判离线）。
    pub online: bool,
    /// 停用标志（停用即踢线）。
    pub disabled: bool,
    /// 系统事实标签（sisyphus/os、sisyphus/arch、sisyphus/container；由
    /// 注册/心跳上报，不可手编）。
    pub system_labels: Vec<String>,
    /// 自定义标签（管理员可编辑）。
    pub custom_labels: Vec<String>,
    /// 并发槽位数。
    pub max_concurrency: i32,
    /// 在途任务数（running/unknown 占槽，ADR-0008 中心化计数）。
    pub active_jobs: i64,
    /// 最近心跳时间（Unix 毫秒；从未在线为空）。
    pub last_seen_at: Option<i64>,
    /// 磁盘占用（ADR-0019：卷级/缓存/工作区最近采样；从未上报为空）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_usage: Option<DiskUsageDto>,
    /// 日志归档积压与压力（离线后保留最后报告）。
    pub log_buffer: Option<sisyphus_store::logs::agent_log_buffers::LogBufferReport>,
    /// 握手上报的 Agent 版本（ADR-0017；从未握手为空）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<VersionDto>,
    /// 版本是否兼容（落在 N-1 窗口内；过旧/过新为 false，ADR-0017 四态派生面）。
    pub version_compatible: bool,
    /// 排空/升级中（在线但不可派发——pending 升级指令或 draining/downloading/
    /// swapping/restarting 阶段；fallback 与无升级为 false，ADR-0017）。
    pub draining: bool,
    /// 升级阶段（draining/downloading/swapping/restarting/fallback；无升级为空）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upgrade_phase: Option<String>,
    /// 升级失败原因（fallback 时记；否则为空）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upgrade_error: Option<String>,
    /// 创建时间（Unix 毫秒）。
    pub created_at: i64,
    /// 最后更新时间（Unix 毫秒）。
    pub updated_at: i64,
}

/// 语义版本号（与 proto `Version` 同构；握手版本落库后回显）。
#[derive(Debug, Serialize, ToSchema, PartialEq, Eq)]
pub struct VersionDto {
    /// 主版本。
    pub major: u32,
    /// 次版本。
    pub minor: u32,
    /// 补丁版本。
    pub patch: u32,
}

impl VersionDto {
    /// 从 store [`AgentVersion`](sisyphus_store::agents::sqlite::AgentVersion) 转。
    pub fn from_agent(v: sisyphus_store::agents::sqlite::AgentVersion) -> Self {
        Self {
            major: v.major,
            minor: v.minor,
            patch: v.patch,
        }
    }
}

/// 卷级磁盘占用（详情视图）。
#[derive(Debug, Serialize, ToSchema)]
pub struct VolumeUsageDto {
    /// 挂载点/盘符。
    pub mount_point: String,
    /// 总量（字节）。
    pub total_bytes: i64,
    /// 剩余量（字节）。
    pub free_bytes: i64,
}

/// 磁盘占用视图（ADR-0019：随心跳上报入库）。
#[derive(Debug, Serialize, ToSchema)]
pub struct DiskUsageDto {
    /// 卷级剩余/总量（多卷逐项）。
    pub volumes: Vec<VolumeUsageDto>,
    /// 缓存占用（记账值）。
    pub cache_bytes: i64,
    /// 工作区占用最近采样。
    pub workspace_bytes: i64,
}

/// 建条目响应：token 与注册码明文仅此一次返回（此后任何端点不再出现值；
/// 库里只存各自哈希，任何端点都无法找回）。
#[derive(Debug, Serialize, ToSchema)]
pub struct CreatedAgentResponse {
    /// per-Agent 通道 token（`sisa_` + 43 字符）。请立即保存：本响应是
    /// 唯一一次出现。
    pub token: String,
    /// 一次性注册码（`sisa_reg_` + 43 字符；注册码换 token 流程随 Agent
    /// 批次，本批建条目即签发 token）。
    pub register_code: String,
    /// Agent 管理视图。
    pub agent: AgentResponse,
}

/// 注册码换 token 请求体（票 #57，Spec B3 §7）：Agent 启动凭 `--reg-key`
/// 兑码，body 带构建机名 + 注册码（注册码哈希查行定位 Agent——一次性、
/// 24h 短有效期、未停用才放行）。
#[derive(Debug, Deserialize, ToSchema)]
pub struct RegisterAgentRequest {
    /// 构建机名（与建条目时一致；仅用于核对/审计，不参与寻径）。
    pub name: String,
    /// 一次性注册码（`sisa_reg_` + 43 字符，建条目响应签发）。
    pub register_code: String,
}

/// 注册码兑 token 响应：per-Agent 通道 token（`sisa_` + 43 字符）。
///
/// 兑码即换新（库里只存哈希、旧明文不可找回，兑码时重新签发并吊销旧
/// token）——注册码换 token 的「换」语义由此兑现；此后 Agent 以此 token
/// 直连，注册码置已用。
#[derive(Debug, Serialize, ToSchema)]
pub struct RegisterAgentResponse {
    /// per-Agent 通道 token（`sisa_` + 43 字符）。请立即保存：注册码兑完
    /// 即作废，本响应是 token 唯一一次出现（此后直连不再需要注册码）。
    pub token: String,
}

/// 升级指令请求体（全局 admin；全量与单台共用）。
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpgradeCommandRequest {
    /// 目标升级包名（ADR-0010 规范 `sisyphus-agent-<ver>-<os>-<arch>`；已上传）。
    pub package_name: String,
}

/// 全量升级受理摘要（202）。
#[derive(Debug, Serialize, ToSchema)]
pub struct UpgradeIssuedSummary {
    /// 目标升级包名。
    pub package_name: String,
    /// 已下发（含在线即送与离线挂起补发）的 Agent 数。
    pub issued: u64,
    /// 跳过数（已在目标版本，无需升级）。
    pub skipped: u64,
}

/// 工作区清理请求体（per-Agent；pipeline/job 皆空 = 全清，job 空 = 该 pipeline 全部）。
#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct WorkspaceCleanRequest {
    /// pipeline 名（空 = 全清）。
    #[serde(default)]
    pub pipeline: Option<String>,
    /// 任务名（空 = 清该 pipeline 全部）。
    #[serde(default)]
    pub job: Option<String>,
}

/// 缓存删除请求体（per-Agent；key 空 = 全清）。
#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct CacheDeleteRequest {
    /// 缓存 key（空 = 全清；非空 = 跨 pipeline 匹配完整 key）。
    #[serde(default)]
    pub key: Option<String>,
}

/// 工作区条目（per-Agent 列表，经通道往返；ADR-0011）。
#[derive(Debug, Serialize, ToSchema)]
pub struct WorkspaceEntryDto {
    /// pipeline 名。
    pub pipeline: String,
    /// 任务名。
    pub job: String,
    /// 工作区绝对路径（Agent 侧）。
    pub path: String,
    /// 最近使用时刻（Unix 毫秒）。
    pub last_used_at_ms: i64,
}

/// 工作区列表响应（per-Agent，经通道往返）。
#[derive(Debug, Serialize, ToSchema)]
pub struct WorkspaceListResponse {
    /// 工作区条目。
    pub entries: Vec<WorkspaceEntryDto>,
}

/// 缓存条目（per-Agent 列表，经通道往返；ADR-0012）。
#[derive(Debug, Serialize, ToSchema)]
pub struct CacheEntryDto {
    /// 缓存 key（含 files 哈希后缀）。
    pub key: String,
    /// 所属 pipeline。
    pub pipeline: String,
    /// 字节数。
    pub size_bytes: i64,
    /// 最近使用时刻（Unix 毫秒）。
    pub last_used_at_ms: i64,
}

/// 缓存列表响应（per-Agent，经通道往返）。
#[derive(Debug, Serialize, ToSchema)]
pub struct CacheListResponse {
    /// 缓存条目。
    pub entries: Vec<CacheEntryDto>,
}

/// 建 Agent 条目（全局 admin）：签发 token + 注册码，落库行（离线、未
/// 停用；系统标签空——由首次连接上报）。
#[utoipa::path(
    post,
    path = "/api/v1/agents",
    tag = "agents",
    request_body = CreateAgentRequest,
    responses(
        (status = 201, description = "已创建；token 与注册码明文仅此一次返回", body = CreatedAgentResponse),
        (status = 401, description = "未认证", body = ErrorBody),
        (status = 403, description = "非全局管理员", body = ErrorBody),
        (status = 409, description = "Agent 名已存在", body = ErrorBody),
        (status = 422, description = "输入校验失败（名非空/字符集、标签形态、槽位 >= 1）", body = ErrorBody),
    )
)]
pub(crate) async fn create(
    Extension(app): Extension<AgentApplication>,
    RequireGlobalAdmin(auth): RequireGlobalAdmin,
    body: Bytes,
) -> Result<(StatusCode, Json<CreatedAgentResponse>), ApiError> {
    let req: CreateAgentRequest = parse_body(&body)?;
    let created = app
        .create(CreateInput {
            name: req.name,
            custom_labels: req.custom_labels,
            max_concurrency: req.max_concurrency,
            now: now_ms(),
            actor: auth.username,
        })
        .await
        .map_err(map_agent_error)?;
    Ok((
        StatusCode::CREATED,
        Json(CreatedAgentResponse {
            token: created.token,
            register_code: created.register_code,
            agent: to_response(&app, created.row).await?,
        }),
    ))
}

/// 注册码换 token（票 #57，Spec B3 §7 唯一动 server 的面）：Agent 凭
/// `--reg-key` 兑码换长期 token。**公开端点**（不经认证中间件——Agent
/// 此刻只有注册码没有 token，与 login 同档放行）。
///
/// 校验序（票 #57 AC）：注册码哈希匹配（无效 404）→ 一次性未用（已用
/// 409）→ 短有效期（过期 403）→ Agent 未停用（停用 403）→ 兑码：签发
/// 新 token 换旧（库里只存哈希、旧明文不可找回，「换」由重新签发兑现，
/// 顺带吊销任何外泄的旧 token）+ 注册码置已用。兑码原子闸在 store 层
/// （`redeem_register_code` 条件更新，并发双换只成一个）。
#[utoipa::path(
    post,
    path = "/api/v1/agent/register",
    tag = "agents",
    request_body = RegisterAgentRequest,
    responses(
        (status = 200, description = "已兑码：返回 per-Agent token（sisa_ + 43 字符；注册码置已用、token 换新）", body = RegisterAgentResponse),
        (status = 403, description = "注册码已过期，或 Agent 已停用", body = ErrorBody),
        (status = 404, description = "注册码无效（哈希无匹配）", body = ErrorBody),
        (status = 409, description = "注册码已使用（一次性）", body = ErrorBody),
        (status = 422, description = "输入校验失败（name/register_code 非空）", body = ErrorBody),
    )
)]
pub(crate) async fn register(
    Extension(app): Extension<AgentApplication>,
    body: Bytes,
) -> Result<Json<RegisterAgentResponse>, ApiError> {
    let req: RegisterAgentRequest = parse_body(&body)?;
    let registered = app
        .register(RegisterInput {
            name: req.name,
            register_code: req.register_code,
            now: now_ms(),
        })
        .await
        .map_err(map_agent_error)?;
    tracing::info!(agent = %registered.agent_name, "agent 凭注册码兑 token 成功");
    Ok(Json(RegisterAgentResponse {
        token: registered.token,
    }))
}

fn map_agent_error(error: AgentError) -> ApiError {
    match error {
        AgentError::Validation(issues) => ApiError::validation(
            "Agent 输入校验失败",
            issues
                .into_iter()
                .map(|issue| ValidationIssue {
                    path: issue.path,
                    message: issue.message,
                })
                .collect(),
        ),
        AgentError::Conflict(message) => ApiError::conflict(message),
        AgentError::NotFound(message) => ApiError::resource_not_found(message),
        AgentError::Forbidden(message) => ApiError::forbidden(message),
        AgentError::Storage(error) => ApiError::internal("agent application", &error),
        AgentError::TokenGeneration => {
            ApiError::internal("agent create", &"连续撞唯一约束，随机源疑似异常")
        }
    }
}

/// Agent 清单（全局 admin；按名排序，含已停用，无凭据值形态）。
#[utoipa::path(
    get,
    path = "/api/v1/agents",
    tag = "agents",
    responses(
        (status = 200, description = "全部 Agent（按名排序，含已停用）", body = [AgentResponse]),
        (status = 401, description = "未认证", body = ErrorBody),
        (status = 403, description = "非全局管理员", body = ErrorBody),
    )
)]
pub(crate) async fn list(
    Extension(app): Extension<AgentApplication>,
    RequireGlobalAdmin(_auth): RequireGlobalAdmin,
) -> Result<Json<Vec<AgentResponse>>, ApiError> {
    let rows = app.list().await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(to_response(&app, row).await?);
    }
    Ok(Json(out))
}

/// Agent 详情（全局 admin）：在线/标签/槽位/磁盘占用。
#[utoipa::path(
    get,
    path = "/api/v1/agents/{name}",
    tag = "agents",
    params(("name" = String, Path, description = "构建机名")),
    responses(
        (status = 200, description = "Agent 详情（含在途任务数/磁盘占用）", body = AgentResponse),
        (status = 401, description = "未认证", body = ErrorBody),
        (status = 403, description = "非全局管理员", body = ErrorBody),
        (status = 404, description = "Agent 不存在", body = ErrorBody),
    )
)]
pub(crate) async fn get_one(
    Extension(app): Extension<AgentApplication>,
    RequireGlobalAdmin(_auth): RequireGlobalAdmin,
    Path(name): Path<String>,
) -> Result<Json<AgentResponse>, ApiError> {
    let row = app
        .get_by_name(&name)
        .await?
        .ok_or_else(|| ApiError::resource_not_found(format!("Agent {name} 不存在")))?;
    Ok(Json(to_response(&app, row).await?))
}

/// 启停 / 编辑（全局 admin）：字段均可选，只更新出现者。停用即踢线——
/// 认证面（下一连接/下一帧）与在线面（心跳不生效）即刻不命中。
#[utoipa::path(
    patch,
    path = "/api/v1/agents/{name}",
    tag = "agents",
    request_body = PatchAgentRequest,
    params(("name" = String, Path, description = "构建机名")),
    responses(
        (status = 200, description = "已更新，返回落定后的 Agent", body = AgentResponse),
        (status = 401, description = "未认证", body = ErrorBody),
        (status = 403, description = "非全局管理员", body = ErrorBody),
        (status = 404, description = "Agent 不存在", body = ErrorBody),
        (status = 422, description = "输入校验失败（标签形态、槽位 >= 1）", body = ErrorBody),
    )
)]
pub(crate) async fn patch(
    Extension(app): Extension<AgentApplication>,
    RequireGlobalAdmin(auth): RequireGlobalAdmin,
    Path(name): Path<String>,
    body: Bytes,
) -> Result<Json<AgentResponse>, ApiError> {
    let req: PatchAgentRequest = parse_body(&body)?;
    let updated = app
        .patch(PatchInput {
            name,
            disabled: req.disabled,
            max_concurrency: req.max_concurrency,
            custom_labels: req.custom_labels,
            actor: auth.username,
            now: now_ms(),
        })
        .await
        .map_err(map_agent_error)?;
    Ok(Json(to_response(&app, updated).await?))
}

// -----------------------------------------------------------------------
// 升级指令（B5-T4，ADR-0017）：全量 / 单台。升级指令持久化（pending_upgrade）
// + 在线即送（经通道）、离线挂起（重连补发由 sched 兑现）。排空由 Agent 侧
// 自驱动（收到指令即排空，ADR-0017），server 只下发 + 读 UpgradeStatus。
// -----------------------------------------------------------------------

/// 全量升级（全局 admin）：向所有「版本非目标包」的未停用 Agent 下发升级
/// 指令。在线即送、离线挂起（重连补发）；已在目标版本者跳过（免无谓排空重启）。
#[utoipa::path(
    post,
    path = "/api/v1/agents/upgrade",
    tag = "agents",
    request_body = UpgradeCommandRequest,
    responses(
        (status = 202, description = "已受理：issued 在线/挂起下发数，skipped 已在目标版本数", body = UpgradeIssuedSummary),
        (status = 401, body = ErrorBody),
        (status = 403, body = ErrorBody),
        (status = 404, description = "升级包不存在", body = ErrorBody),
        (status = 422, body = ErrorBody),
    )
)]
pub(crate) async fn upgrade_all(
    Extension(app): Extension<AgentApplication>,
    RequireGlobalAdmin(auth): RequireGlobalAdmin,
    body: Bytes,
) -> Result<(StatusCode, Json<UpgradeIssuedSummary>), ApiError> {
    let req: UpgradeCommandRequest = parse_body(&body)?;
    validate_upgrade_request(&req)?;
    let issued = app
        .upgrade_all(&req.package_name, &auth.username, now_ms())
        .await
        .map_err(map_agent_error)?;
    Ok((
        StatusCode::ACCEPTED,
        Json(UpgradeIssuedSummary {
            package_name: issued.package_name,
            issued: issued.issued,
            skipped: issued.skipped,
        }),
    ))
}

/// 单台升级（全局 admin）：强制该 Agent 升级到目标包。已在目标版本 → 409。
#[utoipa::path(
    post,
    path = "/api/v1/agents/{name}/upgrade",
    tag = "agents",
    request_body = UpgradeCommandRequest,
    params(("name" = String, Path, description = "构建机名")),
    responses(
        (status = 202, description = "已受理，返回落定后的 Agent（含升级阶段）", body = AgentResponse),
        (status = 401, body = ErrorBody),
        (status = 403, body = ErrorBody),
        (status = 404, description = "Agent 或升级包不存在", body = ErrorBody),
        (status = 409, description = "Agent 已在目标版本", body = ErrorBody),
        (status = 422, body = ErrorBody),
    )
)]
pub(crate) async fn upgrade_one(
    Extension(app): Extension<AgentApplication>,
    RequireGlobalAdmin(auth): RequireGlobalAdmin,
    Path(name): Path<String>,
    body: Bytes,
) -> Result<(StatusCode, Json<AgentResponse>), ApiError> {
    let req: UpgradeCommandRequest = parse_body(&body)?;
    validate_upgrade_request(&req)?;
    let updated = app
        .upgrade_one(&name, &req.package_name, &auth.username, now_ms())
        .await
        .map_err(map_agent_error)?;
    Ok((
        StatusCode::ACCEPTED,
        Json(to_response(&app, updated).await?),
    ))
}

/// 升级指令请求校验：package_name 非空。
pub(crate) fn validate_upgrade_request(req: &UpgradeCommandRequest) -> Result<(), ApiError> {
    if req.package_name.trim().is_empty() {
        return Err(ApiError::validation(
            "升级指令校验失败",
            vec![ValidationIssue {
                path: "package_name".into(),
                message: "升级包名不能为空".into(),
            }],
        ));
    }
    Ok(())
}

// -----------------------------------------------------------------------
// 工作区 / 缓存清理（B5-T4，ADR-0011/0012）：per-Agent 经通道转发 Agent 侧
// 既有指令。列表经 send_and_await 往返；清理/删除 fire-and-forget（Agent 侧
// 无 ack，仅记日志）。离线 Agent → 409；列表超时 → 504。
// -----------------------------------------------------------------------

/// 工作区列表（全局 admin；经通道往返）。
#[utoipa::path(
    post,
    path = "/api/v1/agents/{name}/workspace/list",
    tag = "agents",
    params(("name" = String, Path, description = "构建机名")),
    responses(
        (status = 200, description = "工作区条目（经通道往返）", body = WorkspaceListResponse),
        (status = 401, body = ErrorBody),
        (status = 403, body = ErrorBody),
        (status = 404, description = "Agent 不存在", body = ErrorBody),
        (status = 409, description = "Agent 离线", body = ErrorBody),
        (status = 504, description = "Agent 在线但未在窗口内回响应", body = ErrorBody),
    )
)]
pub(crate) async fn workspace_list(
    Extension(app): Extension<AgentApplication>,
    RequireGlobalAdmin(_auth): RequireGlobalAdmin,
    Path(name): Path<String>,
) -> Result<Json<WorkspaceListResponse>, ApiError> {
    let row = agent_row(&app, &name).await?;
    let msg = sisyphus_proto::agent::ChannelMessage {
        kind: Some(Kind::WorkspaceCmd(WorkspaceCommand {
            kind: Some(WorkspaceKind::List(WorkspaceListRequest {})),
        })),
    };
    let resp = app
        .sessions_send_and_await(row.id, msg, AwaitKind::WorkspaceList)
        .await
        .map_err(|e| await_to_api_error(e, &name))?;
    let list = match resp.kind {
        Some(Kind::WorkspaceList(l)) => l,
        _ => {
            return Err(ApiError::internal(
                "workspace list",
                &"响应帧非 WorkspaceList",
            ));
        }
    };
    Ok(Json(WorkspaceListResponse {
        entries: list
            .entries
            .into_iter()
            .map(|e| WorkspaceEntryDto {
                pipeline: e.pipeline,
                job: e.job,
                path: e.path,
                last_used_at_ms: e.last_used_at_ms,
            })
            .collect(),
    }))
}

/// 工作区清理（全局 admin；fire-and-forget，Agent 侧无 ack）。
#[utoipa::path(
    post,
    path = "/api/v1/agents/{name}/workspace/clean",
    tag = "agents",
    request_body = WorkspaceCleanRequest,
    params(("name" = String, Path, description = "构建机名")),
    responses(
        (status = 202, description = "已下发清理指令"),
        (status = 401, body = ErrorBody),
        (status = 403, body = ErrorBody),
        (status = 404, description = "Agent 不存在", body = ErrorBody),
        (status = 409, description = "Agent 离线", body = ErrorBody),
    )
)]
pub(crate) async fn workspace_clean(
    Extension(app): Extension<AgentApplication>,
    RequireGlobalAdmin(_auth): RequireGlobalAdmin,
    Path(name): Path<String>,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let req: WorkspaceCleanRequest = parse_body(&body)?;
    let row = agent_row(&app, &name).await?;
    let msg = sisyphus_proto::agent::ChannelMessage {
        kind: Some(Kind::WorkspaceCmd(WorkspaceCommand {
            kind: Some(WorkspaceKind::Clean(PWorkspaceClean {
                pipeline: req.pipeline.unwrap_or_default(),
                job: req.job.unwrap_or_default(),
            })),
        })),
    };
    deliver_fire_and_forget(&app, row.id, msg, &name).await
}

/// 缓存列表（全局 admin；经通道往返）。
#[utoipa::path(
    post,
    path = "/api/v1/agents/{name}/cache/list",
    tag = "agents",
    params(("name" = String, Path, description = "构建机名")),
    responses(
        (status = 200, description = "缓存条目（经通道往返）", body = CacheListResponse),
        (status = 401, body = ErrorBody),
        (status = 403, body = ErrorBody),
        (status = 404, description = "Agent 不存在", body = ErrorBody),
        (status = 409, description = "Agent 离线", body = ErrorBody),
        (status = 504, description = "Agent 在线但未在窗口内回响应", body = ErrorBody),
    )
)]
pub(crate) async fn cache_list(
    Extension(app): Extension<AgentApplication>,
    RequireGlobalAdmin(_auth): RequireGlobalAdmin,
    Path(name): Path<String>,
) -> Result<Json<CacheListResponse>, ApiError> {
    let row = agent_row(&app, &name).await?;
    let msg = sisyphus_proto::agent::ChannelMessage {
        kind: Some(Kind::CacheCmd(CacheCommand {
            kind: Some(CacheKind::List(CacheListRequest {})),
        })),
    };
    let resp = app
        .sessions_send_and_await(row.id, msg, AwaitKind::CacheList)
        .await
        .map_err(|e| await_to_api_error(e, &name))?;
    let list = match resp.kind {
        Some(Kind::CacheList(l)) => l,
        _ => return Err(ApiError::internal("cache list", &"响应帧非 CacheList")),
    };
    Ok(Json(CacheListResponse {
        entries: list
            .entries
            .into_iter()
            .map(|e| CacheEntryDto {
                key: e.key,
                pipeline: e.pipeline,
                size_bytes: e.size_bytes,
                last_used_at_ms: e.last_used_at_ms,
            })
            .collect(),
    }))
}

/// 缓存删除（全局 admin；fire-and-forget，Agent 侧无 ack）。
#[utoipa::path(
    post,
    path = "/api/v1/agents/{name}/cache/delete",
    tag = "agents",
    request_body = CacheDeleteRequest,
    params(("name" = String, Path, description = "构建机名")),
    responses(
        (status = 202, description = "已下发删除指令"),
        (status = 401, body = ErrorBody),
        (status = 403, body = ErrorBody),
        (status = 404, description = "Agent 不存在", body = ErrorBody),
        (status = 409, description = "Agent 离线", body = ErrorBody),
    )
)]
pub(crate) async fn cache_delete(
    Extension(app): Extension<AgentApplication>,
    RequireGlobalAdmin(_auth): RequireGlobalAdmin,
    Path(name): Path<String>,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let req: CacheDeleteRequest = parse_body(&body)?;
    let row = agent_row(&app, &name).await?;
    let msg = sisyphus_proto::agent::ChannelMessage {
        kind: Some(Kind::CacheCmd(CacheCommand {
            kind: Some(CacheKind::Delete(PCacheDelete {
                key: req.key.unwrap_or_default(),
            })),
        })),
    };
    deliver_fire_and_forget(&app, row.id, msg, &name).await
}

/// 按名取 Agent 行（404 不存在）。
async fn agent_row(app: &AgentApplication, name: &str) -> Result<AgentRow, ApiError> {
    app.get_by_name(name)
        .await?
        .ok_or_else(|| ApiError::resource_not_found(format!("Agent {name} 不存在")))
}

/// 经通道往返错误 → API 错误（离线 409 / 超时 504）。
fn await_to_api_error(e: AwaitError, name: &str) -> ApiError {
    match e {
        AwaitError::Offline => ApiError::conflict(format!("Agent {name} 离线，无法经通道查询")),
        AwaitError::Timeout => {
            ApiError::gateway_timeout(format!("Agent {name} 经通道查询超时，请重试"))
        }
    }
}

/// fire-and-forget 指令下发：在线 → 202；离线 → 409；通道错误 → 500。
async fn deliver_fire_and_forget(
    app: &AgentApplication,
    agent_id: i64,
    msg: sisyphus_proto::agent::ChannelMessage,
    name: &str,
) -> Result<StatusCode, ApiError> {
    match app.sessions_send(agent_id, msg).await {
        Ok(true) => Ok(StatusCode::ACCEPTED),
        Ok(false) => Err(ApiError::conflict(format!("Agent {name} 离线，指令未送达"))),
        Err(e) => Err(ApiError::internal("agent command deliver", &e)),
    }
}

/// 组装管理视图：并发读在途任务数（槽位占用，ADR-0008 中心化计数）、磁盘
/// 占用解析（脏 JSON 视为库损坏），与升级面派生字段（版本/排空/升级阶段，
/// ADR-0017 四态派生的真值面）。
async fn to_response(app: &AgentApplication, row: AgentRow) -> Result<AgentResponse, ApiError> {
    let crate::application::agents::Snapshot {
        row,
        active_jobs,
        log_buffer,
        server_version,
    } = app.snapshot(row).await?;
    let disk_usage = row.disk_usage()?.map(|u| DiskUsageDto {
        volumes: u
            .volumes
            .into_iter()
            .map(|v: VolumeUsage| VolumeUsageDto {
                mount_point: v.mount_point,
                total_bytes: v.total_bytes,
                free_bytes: v.free_bytes,
            })
            .collect(),
        cache_bytes: u.cache_bytes,
        workspace_bytes: u.workspace_bytes,
    });
    // 派生字段先算（仅借用 row），再在 struct literal 里 move row.name 等字段。
    let agent_version = row.agent_version()?.map(VersionDto::from_agent);
    let version_compatible = !row.version_incompatible(&server_version)?; // 脏 JSON 透传 5xx
    // 徽标「排空」取 Agent 已上报的升级阶段（upgrade_active），不含 pending_upgrade
    // ——pending 是「指令已排队未回执」，Agent 尚未开始排空（离线时更是从未收到），
    // 对其标「排空」是误报。调度派发门另用 mid_upgrade（pending 也挡）。
    let draining = row.upgrade_active();
    let upgrade_phase = row.upgrade_phase.clone();
    let upgrade_error = row.upgrade_error.clone();
    Ok(AgentResponse {
        log_buffer,
        name: row.name,
        online: row.online,
        disabled: row.disabled,
        system_labels: serde_json::from_str(&row.system_labels)
            .map_err(StoreError::DefinitionJson)?,
        custom_labels: serde_json::from_str(&row.custom_labels)
            .map_err(StoreError::DefinitionJson)?,
        max_concurrency: row.max_concurrency,
        active_jobs,
        last_seen_at: row.last_seen_at,
        disk_usage,
        agent_version,
        version_compatible,
        draining,
        upgrade_phase,
        upgrade_error,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}
