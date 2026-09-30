//! 任务 repo（票 B2c-T1，Spec B2c §2，ADR-0006/0008）：调度状态底座的 jobs 面。
//!
//! 行以 (build_id, stage_index, name, attempt) 唯一：重跑同任务占新行
//! attempt+1，已成功任务的行与结果保留（ADR-0006 重跑语义）。状态全集合
//! 经 [`JobRepo::transition`] 条件更新（终态吸收）：unknown 为离线不判死
//! 中间态（Agent 侧继续跑，重连回归 running）；宽限超时转 failed；Agent
//! 重启丢任务报 aborted（ADR-0008）。sched 的「同任务新 attempt」经
//! [`JobRepo::next_attempt`] 创建。槽位占用计数经 [`JobRepo::active_by_agent`]
//!（running/unknown 在途任务占槽，下发到任务终态）。

use crate::database::StoreError;

/// 任务状态（ADR-0006 失败/重试语义 + ADR-0008 离线/超时处置；
/// 落库文本 `as_str()` 为契约值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    /// 已入 pending 池等待调度（全局 FIFO）。
    Queued,
    /// 已下发且 Agent 确认在跑。
    Running,
    /// 步骤全部成功。
    Succeeded,
    /// 失败（非 allow_failure 即触发 fail-fast 级联）。
    Failed,
    /// 构建取消/同阶段失败级联。
    Cancelled,
    /// 阶段 when 不满足整级跳过 / 级联跳过后续阶段。
    Skipped,
    /// 离线不判死中间态：Agent 侧继续跑，重连回归 running。
    Unknown,
    /// 超时走取消路径的终态。
    Timeout,
    /// Agent 重启丢任务上报的终态（判失败、走 fail-fast）。
    Aborted,
}

impl JobStatus {
    /// 落库文本（schema 取值域）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Skipped => "skipped",
            Self::Unknown => "unknown",
            Self::Timeout => "timeout",
            Self::Aborted => "aborted",
        }
    }

    /// 从落库文本解析（未知值视为库损坏）。
    pub fn parse(s: &str) -> Result<Self, StoreError> {
        match s {
            "queued" => Ok(Self::Queued),
            "running" => Ok(Self::Running),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            "skipped" => Ok(Self::Skipped),
            "unknown" => Ok(Self::Unknown),
            "timeout" => Ok(Self::Timeout),
            "aborted" => Ok(Self::Aborted),
            other => Err(StoreError::Db(sqlx::Error::ColumnDecode {
                index: "jobs.status".into(),
                source: format!("未知 jobs.status：{other}").into(),
            })),
        }
    }

    /// 终态集合：queued/running/unknown 之外皆吸收（succeeded/failed/
    /// cancelled/skipped/timeout/aborted 不可再迁移，ADR-0006 全集合）。
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Queued | Self::Running | Self::Unknown)
    }

    /// 是否失败类终态（fail-fast 的触发面：failed/timeout/aborted；
    /// allow_failure 豁免由调用侧按行裁决）。engine 终态裁决与自动重试
    /// 面共用此谓词。
    pub fn is_failure(self) -> bool {
        matches!(self, Self::Failed | Self::Timeout | Self::Aborted)
    }

    /// 是否占用 Agent 槽位（在途任务：下发 ack 到任务终态，ADR-0008）。
    pub fn occupies_slot(self) -> bool {
        matches!(self, Self::Running | Self::Unknown)
    }
}

/// 任务行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRow {
    /// 行 id。
    pub id: i64,
    /// 属主构建 id。
    pub build_id: i64,
    /// 阶段序号（从 0 起；快照内阶段数组的下标）。
    pub stage_index: i32,
    /// 任务名。
    pub name: String,
    /// 任务状态。
    pub status: JobStatus,
    /// 第几次执行（同任务重跑 attempt+1）。
    pub attempt: i32,
    /// 组装好的 ResolvedJobSpec JSON 快照（审计「当时下发什么」）。
    pub spec_json: Option<String>,
    /// 调度到的 Agent 行 id（未调度为空）。
    pub agent_id: Option<i64>,
    /// 已匹配回显的标签（JSON 数组，key=value 字符串）。
    pub labels: String,
    /// 任务超时（分钟，0 = 无限）。
    pub timeout_minutes: i32,
    /// 自动重试次数（耗尽仍失败才算失败）。
    pub retry_count: i32,
    /// allow_failure 豁免 fail-fast。
    pub allow_failure: bool,
    /// 开始时刻（Unix 毫秒）。
    pub started_at: Option<i64>,
    /// 终态时刻（Unix 毫秒）。
    pub finished_at: Option<i64>,
    /// 退出码（可空）。
    pub exit_code: Option<i32>,
    /// 详情（失败原因、缺失机密名、超时等）。
    pub detail: Option<String>,
    /// 判离线转 unknown 的时刻（Unix 毫秒；orphan 宽限计时起点，重连回归
    /// running 清空，ADR-0008）。
    pub unknown_at: Option<i64>,
    /// pending 池等待原因（缺失标签 / 等待上线 / 等待槽位；匹配下发清空）。
    pub waiting_detail: Option<String>,
}

/// 新建任务输入（初始 queued、attempt 由调用侧定——重跑语义的裁决方）。
#[derive(Debug, Clone)]
pub struct NewJob {
    /// 属主构建 id。
    pub build_id: i64,
    /// 阶段序号。
    pub stage_index: i32,
    /// 任务名。
    pub name: String,
    /// 第几次执行（首跑 1；重跑 attempt+1）。
    pub attempt: i32,
    /// ResolvedJobSpec JSON 快照（可空）。
    pub spec_json: Option<String>,
    /// 调度到的 Agent 行 id（可空）。
    pub agent_id: Option<i64>,
    /// 已匹配回显标签（JSON 数组文本）。
    pub labels: Vec<String>,
    /// 任务超时（分钟）。
    pub timeout_minutes: i32,
    /// 自动重试次数。
    pub retry_count: i32,
    /// allow_failure 豁免。
    pub allow_failure: bool,
}
/// Persisted dependency state used by dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DependencyState {
    /// 已有成功来源任务发布的产物。
    Ready,
    /// 来源任务仍在执行或等待执行。
    Pending,
    /// 来源任务不存在，或均已结束但产物未发布。
    Failed(String),
}
