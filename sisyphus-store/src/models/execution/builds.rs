//! 构建 repo（票 B2c-T1，Spec B2c §2，ADR-0006）：调度数据底座的 builds 面。
//!
//! 构建号 per-pipeline 自增：`start` 在事务内读 `MAX(number)+1` 再 INSERT，
//! 撞 `UNIQUE(project_id, pipeline_name, number)` 或 BUSY 即折算 Conflict
//! 重试——与 pipelines 并发保存同一先例，终态号恰为 1..=N 无丢失/回退/重复。
//! 构建号与快照在入队时即定（ADR-0006：定义保存不影响已入队/运行中构建）。
//!
//! FIFO 排队不在这里推进：`start` 一律落 queued，sched 经 [`BuildRepo::running_build`]
//! 判「同 pipeline 同时只跑一条」、经 [`BuildRepo::oldest_queued`] 取最老排队者
//! 提升。状态迁移经 [`BuildRepo::transition`] 条件更新（终态吸收），从失败任务
//! 重跑经 [`BuildRepo::rerun_from_failed`]（同号 attempt+1、快照/触发上下文保留）。
//! fail-fast 级联是跨 builds/jobs 两表的事务化状态迁移（[`BuildRepo::fail_fast_cascade`]）。

use sisyphus_model::validate::BuildSnapshot;

use crate::database::StoreError;

/// A build's immutable artifact and terminal log archive destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildDataBackend {
    /// Files on the Server data volume.
    Local,
    /// Objects in the configured S3-compatible store.
    S3,
}

impl BuildDataBackend {
    /// Database and configuration representation.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::S3 => "s3",
        }
    }

    /// Reject unexpected persisted values rather than choosing another location.
    pub fn parse(value: &str) -> Result<Self, StoreError> {
        match value {
            "local" => Ok(Self::Local),
            "s3" => Ok(Self::S3),
            other => Err(StoreError::InvalidStoredValue(format!(
                "未知构建数据存储后端：{other}"
            ))),
        }
    }
}

/// 构建状态（ADR-0006 生命周期；落库文本 `as_str()` 为契约值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildStatus {
    /// 已排队（FIFO 等待调度）。
    Queued,
    /// 运行中。
    Running,
    /// 全部任务成功。
    Succeeded,
    /// 任务失败（含 fail-fast 级联）。
    Failed,
    /// 构建级取消（排队中移出 / 运行中经通道下发取消）。
    Cancelled,
    /// 任务超时走取消路径的终态。
    Timeout,
}

impl BuildStatus {
    /// 落库文本（schema 取值域）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Timeout => "timeout",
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
            "timeout" => Ok(Self::Timeout),
            other => Err(StoreError::Db(sqlx::Error::ColumnDecode {
                index: "builds.status".into(),
                source: format!("未知 builds.status：{other}").into(),
            })),
        }
    }

    /// 终态集合：queued/running 之外皆吸收（terminal 不可再迁移）。
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Queued | Self::Running)
    }
}

/// 条件更新结果；终态耗时仅在本次更新确实命中终态时返回。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildTransition {
    /// 是否更新了非终态构建行。
    pub changed: bool,
    /// 新终态的构建耗时；排队直接结束时为零，未进终态时为 `None`。
    pub terminal_duration_ms: Option<i64>,
}

/// 构建触发源（手动不建 triggers 行，三种都记在 builds.trigger）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerSource {
    /// 手动触发（参数覆盖 + 可选分支/commit/revision）。
    Manual,
    /// cron 定时触发。
    Cron,
    /// poll SCM 轮询触发。
    Poll,
}

impl TriggerSource {
    /// 落库文本。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Cron => "cron",
            Self::Poll => "poll",
        }
    }

    /// 从落库文本解析（未知值视为库损坏）。
    pub fn parse(s: &str) -> Result<Self, StoreError> {
        match s {
            "manual" => Ok(Self::Manual),
            "cron" => Ok(Self::Cron),
            "poll" => Ok(Self::Poll),
            other => Err(StoreError::Db(sqlx::Error::ColumnDecode {
                index: "builds.trigger".into(),
                source: format!("未知 builds.trigger：{other}").into(),
            })),
        }
    }
}

/// 构建行（`trigger_detail`/`snapshot` 为 JSON 文本——schema 不解析内部，
/// 模型形态由 engine/API 层裁定，与 pipelines.definition 同纪律）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildRow {
    /// 行 id（jobs 引用的外键）。
    pub id: i64,
    /// 属主项目 id。
    pub project_id: i64,
    /// pipeline 名（冗余，快照自持）。
    pub pipeline_name: String,
    /// per-pipeline 自增构建号（从 1 起）。
    pub number: i64,
    /// 构建状态。
    pub status: BuildStatus,
    /// 触发源。
    pub trigger: TriggerSource,
    /// 触发上下文 JSON（触发人/分支/commit/revision/参数覆盖）。
    pub trigger_detail: String,
    /// 重跑次数：从失败任务重跑同号 attempt+1；从头重跑占新号。
    pub attempt: i32,
    /// BuildSnapshot JSON（整份定义 + revision；机密只存名）。
    pub snapshot: String,
    /// Fixed when this build was created; None only for builds predating this setting.
    pub data_backend: Option<BuildDataBackend>,
    /// queued→running 时刻（Unix 毫秒）。
    pub started_at: Option<i64>,
    /// 终态时刻（Unix 毫秒）。
    pub finished_at: Option<i64>,
    /// cancelled 终态时刻（Unix 毫秒）。
    pub cancelled_at: Option<i64>,
    /// 最后变更时间（Unix 毫秒）。
    pub updated_at: i64,
}

/// 开始一次构建的输入（`trigger_detail` 由触发源各自组装 JSON）。
#[derive(Debug, Clone)]
pub struct StartBuild {
    /// 属主项目 id。
    pub project_id: i64,
    /// pipeline 名（快照内亦有，此处作编号/寻径键）。
    pub pipeline_name: String,
    /// 触发源。
    pub trigger: TriggerSource,
    /// 触发上下文 JSON 文本。
    pub trigger_detail: String,
    /// 构建快照（model 类型，repo 负责序列化落库）。
    pub snapshot: BuildSnapshot,
    /// Artifact and terminal log archive destination for this build.
    pub data_backend: BuildDataBackend,
}
