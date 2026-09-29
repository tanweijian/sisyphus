//! 任务 repo（票 B2c-T1，Spec B2c §2，ADR-0006/0008）：调度状态底座的 jobs 面。
//!
//! 行以 (build_id, stage_index, name, attempt) 唯一：重跑同任务占新行
//! attempt+1，已成功任务的行与结果保留（ADR-0006 重跑语义）。状态全集合
//! 经 [`JobRepo::transition`] 条件更新（终态吸收）：unknown 为离线不判死
//! 中间态（Agent 侧继续跑，重连回归 running）；宽限超时转 failed；Agent
//! 重启丢任务报 aborted（ADR-0008）。sched 的「同任务新 attempt」经
//! [`JobRepo::next_attempt`] 创建。槽位占用计数经 [`JobRepo::active_by_agent`]
//!（running/unknown 在途任务占槽，下发到任务终态）。

use sqlx::SqlitePool;

use super::StoreError;

pub use sisyphus_storage::execution::jobs::{DependencyState, JobRow, JobStatus, NewJob};

/// 任务 repo：新建 / 全集合状态迁移 / attempt 重跑 / 槽位与待跑查询。
#[derive(Debug, Clone)]
pub struct JobRepo {
    pool: SqlitePool,
}

impl JobRepo {
    /// 以连接池构造。
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 检查任务快照声明的每个依赖产物是否可供调度。
    pub async fn artifact_dependency_state(
        &self,
        job: &JobRow,
    ) -> Result<DependencyState, StoreError> {
        let Some(spec_json) = job.spec_json.as_deref() else {
            return Ok(DependencyState::Ready);
        };
        let Some(downloads) = serde_json::from_str::<serde_json::Value>(spec_json)
            .ok()
            .and_then(|v| v.get("artifact_downloads").cloned())
            .and_then(|v| v.as_array().cloned())
        else {
            return Ok(DependencyState::Ready);
        };
        for download in downloads {
            let Some(source_name) = download.get("job").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(name) = download.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let sources = sqlx::query_as::<_, (i64, i32, String)>(
                "SELECT id, attempt, status FROM jobs WHERE build_id = ? AND name = ? ORDER BY attempt DESC",
            )
            .bind(job.build_id)
            .bind(source_name)
            .fetch_all(&self.pool)
            .await?;
            if sources.is_empty() {
                return Ok(DependencyState::Failed(format!(
                    "来源任务 {source_name} 不存在"
                )));
            }
            let mut pending = false;
            let mut terminal = true;
            for (source_id, attempt, status) in &sources {
                let exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM artifacts WHERE build_id = ? AND job_id = ? AND attempt = ? AND name = ? AND state = 'ready')
                     OR EXISTS(SELECT 1 FROM artifact_sets WHERE build_id = ? AND job_id = ? AND attempt = ? AND name = ? AND state = 'ready')",
                )
                .bind(job.build_id).bind(source_id).bind(attempt).bind(name)
                .bind(job.build_id).bind(source_id).bind(attempt).bind(name)
                .fetch_one(&self.pool)
                .await?;
                if *status == "succeeded" && exists {
                    pending = false;
                    terminal = false;
                    break;
                }
                if status == "queued" || status == "running" || status == "unknown" {
                    pending = true;
                    terminal = false;
                }
            }
            if pending {
                return Ok(DependencyState::Pending);
            }
            if terminal {
                return Ok(DependencyState::Failed(format!(
                    "依赖产物尚未 ready：任务 {source_name} 的产物 {name}"
                )));
            }
        }
        Ok(DependencyState::Ready)
    }

    /// 新建任务行（初始 queued，无时间戳）。`labels` 序列化为 JSON 数组。
    pub async fn insert(&self, input: NewJob) -> Result<JobRow, StoreError> {
        let labels = serde_json::to_string(&input.labels).map_err(StoreError::DefinitionJson)?;
        let result = sqlx::query(
            "INSERT INTO jobs
                (build_id, stage_index, name, status, attempt, spec_json, agent_id,
                 labels, timeout_minutes, retry_count, allow_failure)
             VALUES (?, ?, ?, 'queued', ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(input.build_id)
        .bind(input.stage_index)
        .bind(&input.name)
        .bind(input.attempt)
        .bind(&input.spec_json)
        .bind(input.agent_id)
        .bind(labels)
        .bind(input.timeout_minutes)
        .bind(input.retry_count)
        .bind(input.allow_failure)
        .execute(&self.pool)
        .await?;
        self.get(result.last_insert_rowid())
            .await
            .map(|row| row.expect("刚插入的行必存在"))
    }

    /// 状态迁移（条件更新，终态吸收）：queued/running/unknown → 目标状态。
    ///
    /// 只有进 running 才记 `started_at`（首次运行时刻，重连回归 running
    /// 保留首启时刻）；排队中直接取消/跳过的任务不落开始时刻（Spec B2c
    /// §2：started_at 即开始执行时刻）。进终态记 `finished_at`；
    /// `exit_code`/`detail` 只在 Some 时覆写（保留历史信息，未知值不清）。
    /// 进 running 清 `unknown_at`（重连回归即结束宽限计时）与
    /// `waiting_detail`（下发即结束等待）；进 unknown 记 `unknown_at`（宽限
    /// 计时起点）。已是终态或行不存在返回 `false`。
    pub async fn transition(
        &self,
        id: i64,
        to: JobStatus,
        exit_code: Option<i32>,
        detail: Option<&str>,
        now: i64,
    ) -> Result<bool, StoreError> {
        let finished = to.is_terminal().then_some(now);
        let started = (to == JobStatus::Running).then_some(now);
        let result = sqlx::query(
            "UPDATE jobs
             SET status = ?, started_at = COALESCE(started_at, ?),
                 finished_at = ?,
                 exit_code = COALESCE(?, exit_code),
                 detail = COALESCE(?, detail),
                 unknown_at = CASE
                     WHEN ? = 'unknown' THEN ?
                     WHEN ? = 'running' THEN NULL
                     ELSE unknown_at END,
                 waiting_detail = CASE WHEN ? = 'running' THEN NULL ELSE waiting_detail END
             WHERE id = ? AND status IN ('queued', 'running', 'unknown')",
        )
        .bind(to.as_str())
        .bind(started)
        .bind(finished)
        .bind(exit_code)
        .bind(detail)
        .bind(to.as_str())
        .bind(now)
        .bind(to.as_str())
        .bind(to.as_str())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 同任务的下一 attempt 新行（ADR-0006 重跑语义：失败任务起继续，
    /// 已成功任务保留）：从当前行复制任务语义字段（spec/labels/超时/重试/
    /// allow_failure），attempt+1 新建 queued 行，返回新行。
    ///
    /// 当前行必须是终态失败类（failed/timeout/aborted——cancelled/skipped
    /// 是外部取消语义，不属重跑面）；非终态返回 `None`，任务不存在返回
    /// [`StoreError::NotFound`]。
    pub async fn next_attempt(&self, id: i64) -> Result<Option<JobRow>, StoreError> {
        let row = self
            .get(id)
            .await?
            .ok_or_else(|| StoreError::NotFound("任务不存在".into()))?;
        if !row.status.is_failure() {
            return Ok(None);
        }
        let next = self
            .insert(NewJob {
                build_id: row.build_id,
                stage_index: row.stage_index,
                name: row.name,
                attempt: row.attempt + 1,
                spec_json: row.spec_json,
                agent_id: None,
                labels: serde_json::from_str(&row.labels).map_err(StoreError::DefinitionJson)?,
                timeout_minutes: row.timeout_minutes,
                retry_count: row.retry_count,
                allow_failure: row.allow_failure,
            })
            .await?;
        Ok(Some(next))
    }

    /// 为任务补写 spec 快照（engine 组装完成后落库，审计「当时下发什么」）。
    /// 任务必须仍 queued（已终态不再补写）；返回 false 表示行不存在或已终态。
    pub async fn set_spec(&self, id: i64, spec_json: &str) -> Result<bool, StoreError> {
        let result =
            sqlx::query("UPDATE jobs SET spec_json = ? WHERE id = ? AND status = 'queued'")
                .bind(spec_json)
                .bind(id)
                .execute(&self.pool)
                .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 某 Agent 当前在途任务数（running/unknown 占槽，ADR-0008）。
    pub async fn active_by_agent(&self, agent_id: i64) -> Result<i64, StoreError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM jobs WHERE agent_id = ? AND status IN ('running', 'unknown')",
        )
        .bind(agent_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(count)
    }

    /// 构建下待入池任务（queued，按阶段/名排序输出稳定——sched 取就绪集）。
    pub async fn queued_by_build(&self, build_id: i64) -> Result<Vec<JobRow>, StoreError> {
        let rows = sqlx::query_as::<_, JobRowTuple>(
            "SELECT id, build_id, stage_index, name, status, attempt, spec_json, agent_id,
                    labels, timeout_minutes, retry_count, allow_failure,
                    started_at, finished_at, exit_code, detail, unknown_at, waiting_detail
             FROM jobs WHERE build_id = ? AND status = 'queued' ORDER BY stage_index, id",
        )
        .bind(build_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(job_from_row).collect()
    }

    /// 构建下全部任务（构建详情视图：阶段/任务状态与耗时）。
    pub async fn list_by_build(&self, build_id: i64) -> Result<Vec<JobRow>, StoreError> {
        let rows = sqlx::query_as::<_, JobRowTuple>(
            "SELECT id, build_id, stage_index, name, status, attempt, spec_json, agent_id,
                    labels, timeout_minutes, retry_count, allow_failure,
                    started_at, finished_at, exit_code, detail, unknown_at, waiting_detail
             FROM jobs WHERE build_id = ? ORDER BY stage_index, id",
        )
        .bind(build_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(job_from_row).collect()
    }

    /// 按行 id 取任务；不存在返回 `None`。
    pub async fn get(&self, id: i64) -> Result<Option<JobRow>, StoreError> {
        let row = sqlx::query_as::<_, JobRowTuple>(
            "SELECT id, build_id, stage_index, name, status, attempt, spec_json, agent_id,
                    labels, timeout_minutes, retry_count, allow_failure,
                    started_at, finished_at, exit_code, detail, unknown_at, waiting_detail
             FROM jobs WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(job_from_row).transpose()
    }

    // -----------------------------------------------------------------------
    // sched 面（票 B2c-T4，ADR-0008）：pending 池 / 在途下发 / 超时 / 宽限 /
    // 取消。所有调度状态都落库（无内存队列），重启从库重建。
    // -----------------------------------------------------------------------

    /// 全局 pending 池：全部 queued 任务按就绪时间 FIFO（同阶段按 id——
    /// 插入序即下发序；跨构建按 build_id——构建号大序即就绪先后），
    /// spec 已组装（engine 下发前完成，见 [`Self::set_spec`]）。
    pub async fn pending_pool(&self) -> Result<Vec<JobRow>, StoreError> {
        let rows = sqlx::query_as::<_, JobRowTuple>(
            "SELECT id, build_id, stage_index, name, status, attempt, spec_json, agent_id,
                    labels, timeout_minutes, retry_count, allow_failure,
                    started_at, finished_at, exit_code, detail, unknown_at, waiting_detail
             FROM jobs WHERE status = 'queued' AND spec_json IS NOT NULL
             ORDER BY build_id, id",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(job_from_row).collect()
    }

    /// 调度：任务从 queued → running、占 Agent 槽位（下发未回执前即占，
    /// 防并发重复下发；回执失败由调用侧回收）。返回 false 表示行不存在
    /// 或已非 queued（并发裁决：同时只有一次下发成功）。
    pub async fn dispatch(&self, id: i64, agent_id: i64, now: i64) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE jobs
             SET status = 'running', agent_id = ?, started_at = COALESCE(started_at, ?),
                 finished_at = NULL, unknown_at = NULL, waiting_detail = NULL
             WHERE id = ? AND status = 'queued'",
        )
        .bind(agent_id)
        .bind(now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 在途回收：running/unknown → queued（下发失败/回执拒绝/Agent 离线
    /// 重发前回池重排）。不动的行（已终态/行不存在）返回 `None`。
    pub async fn revert_to_queued(&self, id: i64) -> Result<Option<JobRow>, StoreError> {
        let result = sqlx::query(
            "UPDATE jobs
             SET status = 'queued', agent_id = NULL, started_at = NULL,
                 unknown_at = NULL, waiting_detail = NULL
             WHERE id = ? AND status IN ('running', 'unknown')",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 0 {
            return Ok(None);
        }
        self.get(id).await
    }

    /// 任务按 Agent 置 waiting_detail（pending 池匹配无果的原因标注；
    /// 供 UI 警示态，ADR-0019「无匹配 Agent/缺标签」分类）。
    pub async fn set_waiting(&self, id: i64, detail: Option<&str>) -> Result<bool, StoreError> {
        let result = sqlx::query("UPDATE jobs SET waiting_detail = ? WHERE id = ?")
            .bind(detail)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 超时扫描：返回已到点（running 且 (now - started_at)/60000 >=
    /// timeout_minutes，timeout_minutes > 0）的任务行——状态迁移由调用侧
    /// （sched）经 [`Self::transition`] 置 timeout 终态。返回行保证仍
    /// running（条件更新防重复裁决）；终态吸收使重复扫描幂等。
    pub async fn timeout_due(&self, now: i64) -> Result<Vec<JobRow>, StoreError> {
        let rows = sqlx::query_as::<_, JobRowTuple>(
            "SELECT id, build_id, stage_index, name, status, attempt, spec_json, agent_id,
                    labels, timeout_minutes, retry_count, allow_failure,
                    started_at, finished_at, exit_code, detail, unknown_at, waiting_detail
             FROM jobs WHERE status = 'running'
               AND timeout_minutes > 0
               AND started_at IS NOT NULL
               AND (? - started_at) / 60000 >= timeout_minutes
             ORDER BY id",
        )
        .bind(now)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(job_from_row).collect()
    }

    /// orphan 宽限扫描输入：unknown 状态、按 unknown_at 排序输出稳定
    /// （调用侧裁决到点后经 [`Self::mark_orphan_failed`] 判败）。
    pub async fn unknown_jobs(&self) -> Result<Vec<JobRow>, StoreError> {
        let rows = sqlx::query_as::<_, JobRowTuple>(
            "SELECT id, build_id, stage_index, name, status, attempt, spec_json, agent_id,
                    labels, timeout_minutes, retry_count, allow_failure,
                    started_at, finished_at, exit_code, detail, unknown_at, waiting_detail
             FROM jobs WHERE status = 'unknown' ORDER BY unknown_at, id",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(job_from_row).collect()
    }

    /// orphan 宽限超时判败（unknown → failed，detail 记宽限超时；调用侧
    /// 已按宽限分钟裁决到点）。返回 false 表示行不存在或已非 unknown。
    pub async fn mark_orphan_failed(&self, id: i64, now: i64) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE jobs
             SET status = 'failed', finished_at = ?,
                 detail = COALESCE(detail, 'orphan 宽限超时：Agent 未恢复')
             WHERE id = ? AND status = 'unknown'",
        )
        .bind(now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 排队中任务移出 pending 池（构建级取消：queued → cancelled，不落
    /// 开始时刻——未运行）。返回受影响行数。
    pub async fn cancel_queued_by_build(&self, build_id: i64, now: i64) -> Result<u64, StoreError> {
        let result = sqlx::query(
            "UPDATE jobs
             SET status = 'cancelled', finished_at = ?, detail = COALESCE(detail, 'build 取消')
             WHERE build_id = ? AND status = 'queued'",
        )
        .bind(now)
        .bind(build_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// 构建在途任务清单（运行中构建取消下发 CancelBuild 用）。
    pub async fn in_flight_by_build(&self, build_id: i64) -> Result<Vec<JobRow>, StoreError> {
        let rows = sqlx::query_as::<_, JobRowTuple>(
            "SELECT id, build_id, stage_index, name, status, attempt, spec_json, agent_id,
                    labels, timeout_minutes, retry_count, allow_failure,
                    started_at, finished_at, exit_code, detail, unknown_at, waiting_detail
             FROM jobs WHERE build_id = ? AND status IN ('running', 'unknown')
             ORDER BY id",
        )
        .bind(build_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(job_from_row).collect()
    }

    /// Agent 在途任务清单（Agent 离线转 unknown、重连重挂、补发挂起取消的
    /// 输入面）。
    pub async fn by_agent(&self, agent_id: i64) -> Result<Vec<JobRow>, StoreError> {
        let rows = sqlx::query_as::<_, JobRowTuple>(
            "SELECT id, build_id, stage_index, name, status, attempt, spec_json, agent_id,
                    labels, timeout_minutes, retry_count, allow_failure,
                    started_at, finished_at, exit_code, detail, unknown_at, waiting_detail
             FROM jobs WHERE agent_id = ? AND status IN ('running', 'unknown')
             ORDER BY id",
        )
        .bind(agent_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(job_from_row).collect()
    }

    /// Agent 判离线：该 Agent 的 running 任务全部转 unknown（离线不判死，
    /// 重连回归 running；unknown_at 记此刻起宽限计时，ADR-0008）。返回
    /// 受影响行数。
    pub async fn agent_offline_to_unknown(
        &self,
        agent_id: i64,
        now: i64,
    ) -> Result<u64, StoreError> {
        let result = sqlx::query(
            "UPDATE jobs
             SET status = 'unknown', unknown_at = ?,
                 detail = COALESCE(detail, 'agent 离线')
             WHERE agent_id = ? AND status = 'running'",
        )
        .bind(now)
        .bind(agent_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// 在途任务按 Agent 回收：running/unknown → queued（Agent 重启丢任务/
    /// 上报不一致时由调用侧裁决——恢复调度的候选，等重新匹配）。
    pub async fn in_flight_by_agent_to_queued(&self, agent_id: i64) -> Result<u64, StoreError> {
        let result = sqlx::query(
            "UPDATE jobs
             SET status = 'queued', agent_id = NULL, started_at = NULL,
                 unknown_at = NULL, waiting_detail = NULL
             WHERE agent_id = ? AND status IN ('running', 'unknown')",
        )
        .bind(agent_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// 挂起取消视图（全库）：构建已取消/失败（含 fail-fast 级联）但任务仍
    /// 在途（running/unknown、agent_id 非空）——CancelBuild 补发的输入面
    /// （离线者挂起，重连经 [`Self::channel_cancel_pending_for_agent`] 对账）。
    pub async fn channel_cancel_pending(&self) -> Result<Vec<JobRow>, StoreError> {
        let rows = sqlx::query_as::<_, JobRowTuple>(
            "SELECT j.id, j.build_id, j.stage_index, j.name, j.status, j.attempt, j.spec_json,
                    j.agent_id, j.labels, j.timeout_minutes, j.retry_count, j.allow_failure,
                    j.started_at, j.finished_at, j.exit_code, j.detail, j.unknown_at, j.waiting_detail
             FROM jobs j JOIN builds b ON b.id = j.build_id
             WHERE b.status IN ('cancelled', 'failed')
               AND j.status IN ('running', 'unknown')
               AND j.agent_id IS NOT NULL
             ORDER BY j.id",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(job_from_row).collect()
    }

    /// 挂起取消视图（按 Agent）：同上但限定某 Agent（重连 JobReported 对账
    /// 补发输入面）。
    pub async fn channel_cancel_pending_for_agent(
        &self,
        agent_id: i64,
    ) -> Result<Vec<JobRow>, StoreError> {
        let rows = sqlx::query_as::<_, JobRowTuple>(
            "SELECT j.id, j.build_id, j.stage_index, j.name, j.status, j.attempt, j.spec_json,
                    j.agent_id, j.labels, j.timeout_minutes, j.retry_count, j.allow_failure,
                    j.started_at, j.finished_at, j.exit_code, j.detail, j.unknown_at, j.waiting_detail
             FROM jobs j JOIN builds b ON b.id = j.build_id
             WHERE b.status IN ('cancelled', 'failed')
               AND j.status IN ('running', 'unknown')
               AND j.agent_id = ?
             ORDER BY j.id",
        )
        .bind(agent_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(job_from_row).collect()
    }

    /// 挂起取消视图（按构建）：同上但限定某构建（fail-fast 级联事件补发
    /// 输入面）。
    pub async fn channel_cancel_pending_for_build(
        &self,
        build_id: i64,
    ) -> Result<Vec<JobRow>, StoreError> {
        let rows = sqlx::query_as::<_, JobRowTuple>(
            "SELECT id, build_id, stage_index, name, status, attempt, spec_json, agent_id,
                    labels, timeout_minutes, retry_count, allow_failure,
                    started_at, finished_at, exit_code, detail, unknown_at, waiting_detail
             FROM jobs
             WHERE build_id = ? AND status IN ('running', 'unknown', 'cancelled')
               AND agent_id IS NOT NULL
             ORDER BY id",
        )
        .bind(build_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(job_from_row).collect()
    }
}

/// jobs 行元组（列形态唯一收敛点，免逐查询散落 `Row::get`）。struct 而非
/// 元组：列数超 sqlx 的 16 列元组上限（`unknown_at`/`waiting_detail` 为
/// B2c-T4 加列后共 18 列）。
#[derive(sqlx::FromRow)]
struct JobRowTuple {
    id: i64,
    build_id: i64,
    stage_index: i32,
    name: String,
    status: String,
    attempt: i32,
    spec_json: Option<String>,
    agent_id: Option<i64>,
    labels: String,
    timeout_minutes: i32,
    retry_count: i32,
    allow_failure: bool,
    started_at: Option<i64>,
    finished_at: Option<i64>,
    exit_code: Option<i32>,
    detail: Option<String>,
    unknown_at: Option<i64>,
    waiting_detail: Option<String>,
}

/// 手工行映射（未知状态取值视为库损坏，与 ScmType 同纪律）。
fn job_from_row(row: JobRowTuple) -> Result<JobRow, StoreError> {
    Ok(JobRow {
        id: row.id,
        build_id: row.build_id,
        stage_index: row.stage_index,
        name: row.name,
        status: JobStatus::parse(&row.status)?,
        attempt: row.attempt,
        spec_json: row.spec_json,
        agent_id: row.agent_id,
        labels: row.labels,
        timeout_minutes: row.timeout_minutes,
        retry_count: row.retry_count,
        allow_failure: row.allow_failure,
        started_at: row.started_at,
        finished_at: row.finished_at,
        exit_code: row.exit_code,
        detail: row.detail,
        unknown_at: row.unknown_at,
        waiting_detail: row.waiting_detail,
    })
}
