//! 触发器 repo（票 B2c-T1，Spec B2c §2，ADR-0016）：cron/poll 触发源落库面。
//!
//! manual 触发不建行（触发即构建，上下文在 builds.trigger_detail）；cron 与
//! poll 各占一行，`UNIQUE(project_id, pipeline_name, kind)` 保证同 pipeline
//! 每类至多一个。spec 为 JSON 文本（cron 表达式 / poll 节奏）——schema 不
//! 解析内部，语义由 trigger 模块裁决。
//!
//! poll 基线（ADR-0016）：创建/启用时记录当前 head 作基线、不触发构建——
//! 只对之后的新提交触发，commit-id 去重。探测失败记入 last_probe_error、
//! 继续按节奏重试、不自动禁用（[`TriggerRepo::record_probe`]）。触发历史以构建的
//! trigger_detail + builds 行呈现，不单独建表（Spec B2c §2）。

use crate::database::StoreError;

/// 触发器行（`spec` 为 JSON 文本——cron 表达式或 poll 节奏的容器）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerRow {
    /// 行 id。
    pub id: i64,
    /// 属主项目 id。
    pub project_id: i64,
    /// pipeline 名。
    pub pipeline_name: String,
    /// 触发源类型（cron/poll；manual 不建行）。
    pub kind: TriggerKind,
    /// 配置 JSON（cron 表达式或 poll 节奏）。
    pub spec: String,
    /// 启停。
    pub enabled: bool,
    /// poll 基线 commit（创建/启用时记录、不触发；之后只对新提交触发）。
    pub baseline_commit: Option<String>,
    /// 最近探测时间（Unix 毫秒）。
    pub last_probe_at: Option<i64>,
    /// 最近探测错误（失败记入、继续按节奏重试）。
    pub last_probe_error: Option<String>,
    /// 创建时间（Unix 毫秒）。
    pub created_at: i64,
    /// 最后更新时间（Unix 毫秒）。
    pub updated_at: i64,
}

/// 触发器类型（ADR-0016：cron 按表达式扫表；poll 按项目节奏轮询）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerKind {
    /// cron 定时触发（表达式由 trigger 模块解析）。
    Cron,
    /// poll SCM 轮询（基线 + commit-id 去重）。
    Poll,
}

impl TriggerKind {
    /// 落库文本（schema 取值域）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cron => "cron",
            Self::Poll => "poll",
        }
    }

    /// 从落库文本解析（未知值视为库损坏）。
    pub fn parse(s: &str) -> Result<Self, StoreError> {
        match s {
            "cron" => Ok(Self::Cron),
            "poll" => Ok(Self::Poll),
            other => Err(StoreError::Db(sqlx::Error::ColumnDecode {
                index: "triggers.kind".into(),
                source: format!("未知 triggers.kind：{other}").into(),
            })),
        }
    }
}

/// 新建/更新触发器输入（PUT/POST 语义由调用侧定；本 repo 只落行）。
#[derive(Debug, Clone)]
pub struct TriggerInput {
    /// 属主项目 id。
    pub project_id: i64,
    /// pipeline 名。
    pub pipeline_name: String,
    /// 触发源类型。
    pub kind: TriggerKind,
    /// 配置 JSON 文本。
    pub spec: String,
    /// 初始启停。
    pub enabled: bool,
}
