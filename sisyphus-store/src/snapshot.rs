//! 概览快照（ADR-0019，票 B5-T7）：当前值聚合 + 事实型警示态，双消费——
//! REST 概览端点（stat 卡 + 警示态 + 最近构建）与 `/metrics` 消费同一份数。
//!
//! 设计约束（ADR-0019）：
//! - **只展示当前值**（stat 卡，普通轮询），不做内存时序与历史曲线；
//! - **事实型警示态**（零阈值配置）：存在无匹配 Agent 的任务 / 有 Agent
//!   离线 / 存在排空·不兼容 Agent——全部由 DB 行推导，不猜阈值；
//! - 数据从 SQLite 聚合（真相源），不遍历磁盘；日志字节由业务日志仓储提供。
//!
//! 队列深度按等待原因分类（ADR-0019「含无匹配 Agent/缺标签原因分类」）：
//! 依据 `jobs.waiting_detail` 的文案前缀归类——文案由调度器的
//! `waiting_reason` 写入，本模块以稳定前缀映射到固定原因标签（低基数，
//! `/metrics` 的 `reason` 标签与快照的队列原因分类共用）。

use std::collections::BTreeMap;

use chrono::{Local, TimeZone};
use sqlx::SqlitePool;

use crate::database::StoreError;
use crate::execution::builds::{BuildRepo, BuildRow};
use crate::projects::repository::Project;

mod postgres;

/// 等待原因前缀（与调度器的 `waiting_reason` 文案对应；解析
/// 前缀做归类，不依赖完整文案——缺标签详情可变）。
const WAIT_NO_ONLINE: &str = "等待匹配 agent：无在线 agent";
const WAIT_MISSING_TAG: &str = "等待匹配 agent：缺标签";
const WAIT_NO_SLOT: &str = "等待匹配 agent：在线 agent 无空槽";
/// 未标注原因（queued 但无 waiting_detail——尚未被匹配扫描标注）。
const WAIT_UNCATEGORIZED: &str = "uncategorized";

/// 最近构建条数上限（概览页「最近构建」区）。
pub const RECENT_BUILDS_LIMIT: usize = 10;

/// 一次快照的当前值（stat 卡 + 警示态输入的聚合）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// 队列深度按原因分类（BTreeMap 保序，输出稳定；键为固定原因标签）。
    pub queue: BTreeMap<&'static str, u64>,
    /// Agent 在线数。
    pub agents_online: u64,
    /// Agent 总数（含停用）。
    pub agents_total: u64,
    /// 槽位占用（running/unknown 在途任务总数）。
    pub slots_used: u64,
    /// 槽位总量（全部在线 Agent 的 max_concurrency 之和）。
    pub slots_total: u64,
    /// 构建终态计数（success/failed/cancelled/timeout）。
    pub builds_terminal: BTreeMap<String, u64>,
    /// 当天完成的构建终态计数（按服务端本地日历日）。
    pub builds_today: BTreeMap<String, u64>,
    /// 产物字节占用（`artifacts.size` 求和）。
    pub artifact_bytes: u64,
    /// 日志字节占用（`logs.data` 压缩体求和）。
    pub log_bytes: u64,
    /// 存在无匹配 Agent 的任务（队列中有等待原因任务）。
    pub has_no_match: bool,
    /// 存在离线 Agent（启用但离线——停用 Agent 离线是预期态，不计）。
    pub has_offline_agent: bool,
    /// 存在排空或版本不兼容 Agent（在线但不可派发）。
    pub has_draining_incompatible: bool,
}

/// Agent portion of a current-value snapshot, supplied by business persistence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentStats {
    /// Connected Agent count.
    pub online: u64,
    /// All Agent rows, including disabled entries.
    pub total: u64,
    /// Enabled Agent exists without a live connection.
    pub has_offline: bool,
    /// Connected Agent is draining or outside the compatible version window.
    pub has_draining_incompatible: bool,
    /// Advertised slots of all connected Agents.
    pub slots_total: u64,
}

impl Snapshot {
    /// 队列总深度（stat 卡）。
    pub fn queue_depth(&self) -> u64 {
        self.queue.values().sum()
    }
}

impl AgentStats {
    /// Derive the same current-value Agent statistics for either repository adapter.
    pub(crate) fn from_rows(
        rows: &[crate::agents::AgentRow],
        version: &crate::agents::AgentVersion,
    ) -> Result<Self, StoreError> {
        let mut stats = Self {
            online: 0,
            total: rows.len() as u64,
            has_offline: false,
            has_draining_incompatible: false,
            slots_total: 0,
        };
        for row in rows {
            if row.online {
                stats.online += 1;
                stats.slots_total += row.max_concurrency as u64;
                if !row.disabled && (row.mid_upgrade() || row.version_incompatible(version)?) {
                    stats.has_draining_incompatible = true;
                }
            } else if !row.disabled {
                stats.has_offline = true;
            }
        }
        Ok(stats)
    }
}

/// 概览快照的 REST 形态在 api/overview.rs 组装（`ToSchema` 契约面）；本模块
/// 只出 [`Snapshot`] 真值 + [`recent_builds`]，rest 形态由 api 层合流。
///
/// 最近构建条目（概览页列表）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentBuild {
    /// 项目名。
    pub project: String,
    /// pipeline 名。
    pub pipeline: String,
    /// per-pipeline 构建号。
    pub number: i64,
    /// 状态（REST 同值域）。
    pub status: &'static str,
    /// 触发源（manual/cron/poll）。
    pub trigger: &'static str,
    /// 触发人（构建触发上下文中的业务用户名）。
    pub trigger_by: String,
    /// 开始时刻（Unix 毫秒；未运行 null）。
    pub started_at: Option<i64>,
    /// 终态时刻（Unix 毫秒）。
    pub finished_at: Option<i64>,
}

impl RecentBuild {
    fn from_row(project_name: &str, row: &BuildRow) -> Self {
        Self {
            project: project_name.to_string(),
            pipeline: row.pipeline_name.clone(),
            number: row.number,
            status: row.status.as_str(),
            trigger: row.trigger.as_str(),
            trigger_by: sisyphus_model::trigger::trigger_by(&row.trigger_detail),
            started_at: row.started_at,
            finished_at: row.finished_at,
        }
    }
}

/// 聚合全部当前值（DB 真相源）。任意聚合失败即整体失败（快照端点 500——
/// 概览是低负载轮询面，不做部分成功；DB 故障时 UI 已有 loadError 降级面）。
pub async fn compute(
    pool: &SqlitePool,
    agents: AgentStats,
    log_bytes: u64,
) -> Result<Snapshot, StoreError> {
    let queue = queue_by_reason(pool).await?;
    let slots_used = slot_stats(pool).await?;
    let builds_terminal = terminal_counts(pool).await?;
    let builds_today = terminal_counts_today(pool).await?;
    let artifact_bytes = scalar_sum(pool, "SELECT COALESCE(SUM(size), 0) FROM artifacts").await?;

    // 无匹配 agent（no_online_agent / missing_labels）才是「构建无法下发」；
    // no_slot 是「有匹配 agent 但无空槽」——调度仍会推进，不该点亮警示
    // （spec 断言：警示语义 = 匹配不上）。
    let has_no_match = queue.iter().any(|(reason, depth)| {
        *depth > 0 && matches!(reason, &"no_online_agent" | &"missing_labels")
    });

    Ok(Snapshot {
        queue,
        agents_online: agents.online,
        agents_total: agents.total,
        slots_used,
        slots_total: agents.slots_total,
        builds_terminal,
        builds_today,
        artifact_bytes,
        log_bytes,
        has_no_match,
        has_offline_agent: agents.has_offline,
        has_draining_incompatible: agents.has_draining_incompatible,
    })
}

/// 队列深度按原因分类：全部 queued 任务（含未组装 spec 的——等待面即整条
/// 排队链，不只看可下发池）。按 `waiting_detail` 前缀归类。
async fn queue_by_reason(pool: &SqlitePool) -> Result<BTreeMap<&'static str, u64>, StoreError> {
    let rows: Vec<Option<String>> =
        sqlx::query_scalar("SELECT waiting_detail FROM jobs WHERE status = 'queued'")
            .fetch_all(pool)
            .await?;
    let mut map: BTreeMap<&'static str, u64> = BTreeMap::new();
    for detail in rows {
        let key = classify(detail.as_deref());
        *map.entry(key).or_insert(0) += 1;
    }
    Ok(map)
}

/// 等待详情 → 固定原因标签（前缀匹配，缺标签详情可变）。
pub fn classify(detail: Option<&str>) -> &'static str {
    match detail {
        Some(d) if d.starts_with(WAIT_NO_ONLINE) => "no_online_agent",
        Some(d) if d.starts_with(WAIT_MISSING_TAG) => "missing_labels",
        Some(d) if d.starts_with(WAIT_NO_SLOT) => "no_slot",
        _ => WAIT_UNCATEGORIZED,
    }
}

/// 槽位占用是 running/unknown 在途任务总数。
async fn slot_stats(pool: &SqlitePool) -> Result<u64, StoreError> {
    let used: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM jobs WHERE status IN ('running', 'unknown')")
            .fetch_one(pool)
            .await?;
    Ok(used as u64)
}

/// 构建终态计数（succeeded/failed/cancelled/timeout）。
async fn terminal_counts(pool: &SqlitePool) -> Result<BTreeMap<String, u64>, StoreError> {
    let rows: Vec<(String, i64)> =
        sqlx::query_as("SELECT status, COUNT(*) FROM builds WHERE status IN ('succeeded', 'failed', 'cancelled', 'timeout') GROUP BY status")
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .map(|(status, count)| (status, count as u64))
        .collect())
}

/// 当天构建终态计数。构建在进入终态时写入 `finished_at`，因此当天口径
/// 以完成时间为准；边界使用服务端本地时区的自然日，避免跨午夜时卡片
/// 继续展示前一天的数据。
async fn terminal_counts_today(pool: &SqlitePool) -> Result<BTreeMap<String, u64>, StoreError> {
    let (start, end) = local_day_bounds();
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT status, COUNT(*) FROM builds
         WHERE status IN ('succeeded', 'failed', 'cancelled', 'timeout')
           AND finished_at >= ? AND finished_at < ?
         GROUP BY status",
    )
    .bind(start)
    .bind(end)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(status, count)| (status, count as u64))
        .collect())
}

fn local_day_bounds() -> (i64, i64) {
    let now = Local::now();
    let today = now.date_naive();
    let tomorrow = today.succ_opt().unwrap_or(today);
    let start = Local
        .from_local_datetime(&today.and_hms_opt(0, 0, 0).expect("有效的日历日"))
        .single()
        .unwrap_or(now)
        .timestamp_millis();
    let end = Local
        .from_local_datetime(&tomorrow.and_hms_opt(0, 0, 0).expect("有效的日历日"))
        .single()
        .unwrap_or(now)
        .timestamp_millis();
    (start, end)
}

/// 单值聚合（`SUM`/`LENGTH` 类；空表 COALESCE 为 0）。
async fn scalar_sum(pool: &SqlitePool, sql: &'static str) -> Result<u64, StoreError> {
    let value: i64 = sqlx::query_scalar(sql).fetch_one(pool).await?;
    Ok(value.max(0) as u64)
}

/// 最近构建（跨项目，按终态/更新时间倒序取前 [`RECENT_BUILDS_LIMIT`]）。
/// `visible_projects` 为调用者可见的项目集（全局 admin 全量、普通用户按
/// 成员过滤）——构建行按项目名归拢，可见性在 API 层（或本函数入参）裁决。
pub async fn recent_builds(
    pool: &SqlitePool,
    visible: &[Project],
    limit: usize,
) -> Result<Vec<RecentBuild>, StoreError> {
    if visible.is_empty() {
        return Ok(Vec::new());
    }
    // 收集可见项目的构建行，按 finished_at（终态）/ started_at / updated_at
    // 倒序取前 limit——「最近构建」的语义是最近有动静的构建。
    let mut builds: Vec<(Project, BuildRow)> = Vec::new();
    for project in visible {
        let rows = BuildRepo::new(pool.clone())
            .list_by_project(project.id)
            .await?;
        builds.extend(rows.into_iter().map(|row| (project.clone(), row)));
    }
    builds.sort_by(|a, b| {
        let a_key = recency_key(&a.1);
        let b_key = recency_key(&b.1);
        b_key.cmp(&a_key)
    });
    Ok(builds
        .into_iter()
        .take(limit)
        .map(|(project, row)| RecentBuild::from_row(&project.name, &row))
        .collect())
}

/// 最近活动键：终态时刻 > 开始时刻 > 更新时刻 > 0（倒序即「最近有动静」）。
fn recency_key(row: &BuildRow) -> i64 {
    row.finished_at
        .or(row.started_at)
        .or(Some(row.updated_at))
        .unwrap_or(0)
}
