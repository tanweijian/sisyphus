//! Agent 注册与心跳的共享行模型（ADR-0008）；仓储实现位于 `sisyphus-persistence`。
//!
//! 双层标签（ADR-0008 能力声明）：system_labels 为系统事实标签（sisyphus/os、
//! sisyphus/arch、sisyphus/container 由注册/心跳上报，不可手编）；custom_labels
//! 为管理员可编辑标签。都存 JSON 数组（key=value 字符串），匹配取并集做
//! AND 全集语义——Agent 必须拥有 job 要求的全部标签。容器任务由调用侧
//! 先行追加 `sisyphus/container=docker` 到标签要求，仓储
//! 只做纯 AND 匹配（隐式追加语义在 sched/engine 面，本缝不猜）。
//!
//! token_hash 存 per-Agent token 的 SHA-256（sisa_ 族，唯一）；register_code_hash
//! 存一次性注册码哈希（注册码换 token 流程随 Agent 批次，本批建条目即签
//! 发）。disabled 停用即踢线：匹配面不命中停用 Agent。槽位占用计数经
//! [`crate::execution::jobs::JobRepo::active_by_agent`]（running/unknown 在途，
//! ADR-0008），持久化层的 Agent 仓储供 sched 判定。

use serde::{Deserialize, Serialize};

use super::StoreError;

// 版本比较是 Agent/Server 共享契约（ADR-0007：唯一共享 crate 单点维护），
// 故本 repo 直接复用 `sisyphus-proto` 的 `peer_too_old`/`peer_too_new` 而不
// 另写一套——N-1 下界逻辑漂移才是真陷阱。`disk_usage` 等结构仍由 gRPC 面做
// proto↔store 转换（store 不持 proto 消息类型），版本比较是这一纪律的例外。
use sisyphus_proto::agent::Version as ProtoVersion;
use sisyphus_proto::version as version_window;

/// Agent 版本（JSON 文本列 `agents.agent_version` 的落库形态；与 proto
/// `Version` 同构——比较时经 `to_proto` 走 proto 的 N-1 窗口逻辑）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentVersion {
    /// 主版本。
    pub major: u32,
    /// 次版本。
    pub minor: u32,
    /// 补丁版本。
    pub patch: u32,
}

impl AgentVersion {
    /// Current Server release version used by persistence dispatch checks.
    pub fn server() -> Self {
        Self::from_proto(&version_window::VERSION)
    }

    /// 从 proto `Version` 转（gRPC 握手面上报后落库前的转换）。
    pub fn from_proto(v: &ProtoVersion) -> Self {
        Self {
            major: v.major,
            minor: v.minor,
            patch: v.patch,
        }
    }

    /// 转 proto `Version`（比较走 proto 的窗口判定）。AgentVersion 为 Copy，按值取。
    fn to_proto(self) -> ProtoVersion {
        ProtoVersion {
            major: self.major,
            minor: self.minor,
            patch: self.patch,
        }
    }

    /// 是否过旧（< N-1 下界）：任务面拒派、升级面保留（ADR-0017）。
    pub fn too_old(&self, server: &AgentVersion) -> bool {
        version_window::peer_too_old(&self.to_proto(), &server.to_proto())
    }

    /// 是否过新（> Server）：握手即拒连（ADR-0010），连上的 Agent 不会过新。
    pub fn too_new(&self, server: &AgentVersion) -> bool {
        version_window::peer_too_new(&self.to_proto(), &server.to_proto())
    }

    /// 是否落在 N-1 兼容窗口内（既不过新也不过旧）——可派发。
    pub fn in_window(&self, server: &AgentVersion) -> bool {
        version_window::peer_in_window(&self.to_proto(), &server.to_proto())
    }
}

/// 待补发的升级指令（JSON 文本列 `agents.pending_upgrade`；与 proto
/// `UpgradeCommand` 三字段同构）。已下发但未收 `UpgradeStatus` 回执——离线
/// Agent 重连补发面（ADR-0017，与取消指令同机制）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingUpgrade {
    /// 发行包文件名（ADR-0010 规范 `sisyphus-agent-<ver>-<os>-<arch>`）。
    pub package_name: String,
    /// 包的 SHA-256（十六进制小写；Agent 下载后校验）。
    pub sha256: String,
    /// 包下载 URL（相对路径，Agent 侧按 `api_url` 解析为绝对）。
    pub download_url: String,
}

impl PendingUpgrade {
    /// 映射为 proto `UpgradeCommand`（下发与补发共用，单点构造避免两处字段
    /// 拷贝漂移）。`download_url` 为相对路径，Agent 侧按 `api_url` 解析。
    pub fn to_upgrade_command(&self) -> sisyphus_proto::agent::UpgradeCommand {
        sisyphus_proto::agent::UpgradeCommand {
            package_name: self.package_name.clone(),
            sha256: self.sha256.clone(),
            download_url: self.download_url.clone(),
        }
    }
}

/// 卷级磁盘占用（ADR-0019：随心跳上报的 statvfs/GetDiskFreeSpaceEx 值）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeUsage {
    /// 挂载点/盘符。
    pub mount_point: String,
    /// 总量（字节）。
    pub total_bytes: i64,
    /// 剩余量（字节）。
    pub free_bytes: i64,
}

/// Agent 磁盘占用上报的落库形态（JSON 文本列 `agents.disk_usage`，可空；
/// 解析收在 [`AgentRow::disk_usage`] 返回前，schema 不拆内里）。
///
/// 与 proto `DiskUsage` 同构（卷级 + 缓存占用 + 工作区最近采样），由
/// gRPC 面把 proto 消息转成此形态落库（store 不依赖 proto，转换在调用侧）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDiskUsage {
    /// 卷级剩余/总量（多卷逐项）。
    pub volumes: Vec<VolumeUsage>,
    /// 缓存占用（记账值，ADR-0012 registry）。
    pub cache_bytes: i64,
    /// 工作区占用最近采样（ADR-0019，Agent 后台任务降频采样）。
    pub workspace_bytes: i64,
}

/// Agent 行（`system_labels`/`custom_labels`/`disk_usage` 为 JSON 文本——
/// 匹配取并集由 [`Self::all_labels`] 收敛、磁盘占用经 [`Self::disk_usage`]
/// 解析，schema 不解析内部）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRow {
    /// 行 id（jobs.agent_id 引用）。
    pub id: i64,
    /// 构建机名（唯一）。
    pub name: String,
    /// Agent token 的 SHA-256（明文永不落库）。
    pub token_hash: String,
    /// 系统事实标签 JSON（sisyphus/os、sisyphus/arch、sisyphus/container）。
    pub system_labels: String,
    /// 自定义标签 JSON（管理员可编辑）。
    pub custom_labels: String,
    /// 并发槽位数（默认 1）。
    pub max_concurrency: i32,
    /// 是否在线（心跳 45s 无更新判离线，ADR-0008）。
    pub online: bool,
    /// 是否停用（停用即踢线，不匹配任务）。
    pub disabled: bool,
    /// 最近心跳时间（Unix 毫秒）。
    pub last_seen_at: Option<i64>,
    /// 磁盘占用 JSON（ADR-0019；从未上报为空）。
    pub disk_usage: Option<String>,
    /// 一次性注册码的 SHA-256（注册码换 token 流程随 Agent 批次）。
    pub register_code_hash: String,
    /// 注册码是否已兑（一次性置位：兑码即 1，防重放，票 #57）。
    pub register_code_used: bool,
    /// 注册码有效期截止（Unix 毫秒；ADR-0010：一次性 + 24h 过期。迁移前
    /// 既有行为空 = 不失效的遗留语义）。
    pub register_code_expires_at: Option<i64>,
    /// 握手上报的 Agent 版本 JSON（ADR-0017；null = 从未握手）。
    pub agent_version: Option<String>,
    /// 升级阶段（draining/downloading/swapping/restarting/fallback；null =
    /// 无升级在进行，ADR-0017）。
    pub upgrade_phase: Option<String>,
    /// 升级失败原因（fallback 时记；否则 null）。
    pub upgrade_error: Option<String>,
    /// 待补发升级指令 JSON（[`PendingUpgrade`]；null = 无待补发）。
    pub pending_upgrade: Option<String>,
    /// 创建时间（Unix 毫秒）。
    pub created_at: i64,
    /// 最后更新时间（Unix 毫秒）。
    pub updated_at: i64,
}

/// 升级中阶段集合（排空/下载/换入/重启中——不派新任务；fallback 与 null
/// 视为可派发，ADR-0017）。
const MID_UPGRADE_PHASES: &[&str] = &["draining", "downloading", "swapping", "restarting"];

impl AgentRow {
    /// 全部标签取并集（系统 + 自定义；匹配语义的输入集合）。
    pub fn all_labels(&self) -> Result<Vec<String>, StoreError> {
        let mut labels: Vec<String> =
            serde_json::from_str(&self.system_labels).map_err(StoreError::DefinitionJson)?;
        let custom: Vec<String> =
            serde_json::from_str(&self.custom_labels).map_err(StoreError::DefinitionJson)?;
        labels.extend(custom);
        Ok(labels)
    }

    /// 磁盘占用解析（从未上报为 `None`；脏 JSON 视为库损坏）。
    pub fn disk_usage(&self) -> Result<Option<AgentDiskUsage>, StoreError> {
        self.disk_usage
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(StoreError::DefinitionJson)
    }

    /// 握手版本解析（从未握手为 `None`；脏 JSON 视为库损坏）。
    pub fn agent_version(&self) -> Result<Option<AgentVersion>, StoreError> {
        self.agent_version
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(StoreError::DefinitionJson)
    }

    /// 待补发升级指令解析（无待补发为 `None`；脏 JSON 视为库损坏）。
    pub fn pending_upgrade(&self) -> Result<Option<PendingUpgrade>, StoreError> {
        self.pending_upgrade
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(StoreError::DefinitionJson)
    }

    /// 是否处于升级中（Agent 已上报 draining/downloading/swapping/restarting 阶段）。
    /// 不含 `pending_upgrade`——「已上报」是诚实分界：pending 是「已下发未回执」，
    /// Agent 尚未开始排空（离线时更是从未收到）。UI 徽标据此展示「排空」，
    /// 避免对「指令已排队但 Agent 还没动」的 Agent 误报排空。
    pub fn upgrade_active(&self) -> bool {
        self.upgrade_phase
            .as_deref()
            .is_some_and(|p| MID_UPGRADE_PHASES.contains(&p))
    }

    /// 是否处于升级中（排空/下载/换入/重启中，**或有待补发指令**）：不派新任务
    /// （ADR-0017「在线但不可派发」）。fallback 与无升级视为可派发。
    ///
    /// 比 [`Self::upgrade_active`] 多含 `pending_upgrade`——这是**调度派发门**的
    /// 语义：指令已排队即不应再派新任务（否则新任务下发后即被 Agent 排空拒
    /// 收），把「下发到回执」窗口也关闭。UI 徽标用 [`Self::upgrade_active`]，
    /// 调度派发门用本方法。
    pub fn mid_upgrade(&self) -> bool {
        self.pending_upgrade.is_some() || self.upgrade_active()
    }

    /// 是否版本不兼容（过旧或过新；ADR-0017 任务面拒连）。脏 `agent_version`
    /// JSON 视为库损坏——返回 `Err` 而非静默判兼容（否则损坏数据会绕过 N-1
    /// 拒派门）。从未握手（无版本）视为兼容——无版本的 Agent 不会在线（握手
    /// 即落版本），离线者本就不派。
    pub fn version_incompatible(&self, server: &AgentVersion) -> Result<bool, StoreError> {
        match self.agent_version()? {
            Some(v) => Ok(v.too_old(server) || v.too_new(server)),
            None => Ok(false),
        }
    }

    /// 是否可派发（在线 + 未停用 + 非升级中 + 版本兼容；槽位由
    /// 持久化层的仓储另判）。调度候选过滤的单点谓词。脏
    /// `agent_version` JSON 透传为 `Err`（库损坏不静默放行）。
    pub fn dispatchable(&self, server: &AgentVersion) -> Result<bool, StoreError> {
        Ok(self.online
            && !self.disabled
            && !self.mid_upgrade()
            && !self.version_incompatible(server)?)
    }
}

/// 建条目后立刻签发 token（最小注册面）在调用侧组装：本 repo 只落库行，
/// token 生成与哈希由 Server 负责（与 PAT 同纪律：明文只在创建
/// 响应出现一次）。disk_usage 不在建条目面：随心跳上报（ADR-0019）。
#[derive(Debug, Clone)]
pub struct NewAgent {
    /// 构建机名（唯一）。
    pub name: String,
    /// Agent token 的 SHA-256（sisa_ 族）。
    pub token_hash: String,
    /// 系统标签 JSON 数组文本（首建时可为空数组，注册/心跳上报）。
    pub system_labels: String,
    /// 自定义标签 JSON 数组文本。
    pub custom_labels: String,
    /// 并发槽位数。
    pub max_concurrency: i32,
    /// 一次性注册码的 SHA-256。
    pub register_code_hash: String,
    /// 注册码有效期截止（Unix 毫秒；建条目即签 24h，ADR-0010）。
    pub register_code_expires_at: i64,
}
