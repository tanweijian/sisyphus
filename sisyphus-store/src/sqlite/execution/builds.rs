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

use sqlx::SqlitePool;

use super::{StoreError, is_busy, is_unique_violation, now_ms};

/// 构建号竞争/条件更新冲突的最大重试次数（与 pipelines 保存同形）。
///
/// 16 对 ~12 并发偏紧——乐观重试遇 CI 调度抖动 + BUSY 折算曾致
/// `concurrent_starts_keep_numbers_monotonic` flake（重试耗尽 panic）；
/// 抬到 64 给 N 级并发留 ~N× 余量。重试仅在竞争时发生，零稳态成本。
const MAX_START_ATTEMPTS: usize = 64;

pub use crate::models::execution::builds::*;

/// 构建 repo：开始（编号并发单调）/ 状态迁移 / FIFO 查询 / 重跑 / fail-fast 级联。
#[derive(Debug, Clone)]
pub struct BuildRepo {
    pool: SqlitePool,
}

impl BuildRepo {
    /// 以连接池构造。
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Pin pre-upgrade builds before accepting work under a changed instance setting.
    /// Existing object metadata takes precedence over the previously recorded S3 identity.
    pub async fn pin_legacy_data_backends(&self) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE builds SET data_backend = CASE
                WHEN EXISTS (SELECT 1 FROM artifacts a WHERE a.build_id = builds.id AND a.backend = 's3')
                  OR EXISTS (SELECT 1 FROM log_archives l JOIN jobs j ON j.id = l.job_id WHERE j.build_id = builds.id AND l.backend = 's3') THEN 's3'
                WHEN EXISTS (SELECT 1 FROM artifacts a WHERE a.build_id = builds.id AND a.backend = 'local')
                  OR EXISTS (SELECT 1 FROM log_archives l JOIN jobs j ON j.id = l.job_id WHERE j.build_id = builds.id AND l.backend = 'local') THEN 'local'
                WHEN EXISTS (SELECT 1 FROM s3_backend_identity) THEN 's3'
                ELSE 'local' END
             WHERE data_backend IS NULL",
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 开始一次构建：分配 per-pipeline 下一个构建号并落 queued 行。
    ///
    /// 并发触发同一 pipeline 时，事务内 `MAX(number)+1` + UNIQUE 约束
    /// 保证每次调用拿到互不相同的号；冲突/BUSY 折算 Conflict 重试，
    /// 终态号恰为 1..=N（无丢失、无回退、无重复）。
    pub async fn start(&self, input: StartBuild) -> Result<BuildRow, StoreError> {
        let mut last_conflict = None;
        for _ in 0..MAX_START_ATTEMPTS {
            match self.start_once(&input).await {
                Ok(row) => return Ok(row),
                Err(StoreError::Conflict(e)) => last_conflict = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(StoreError::Conflict(
            last_conflict.unwrap_or_else(|| "并发构建号竞争重试耗尽".into()),
        ))
    }

    /// 单次开始尝试：事务内 `MAX(number)+1` 后 INSERT（attempt=1、queued）。
    /// 唯一冲突（两个并发触发读到同一 MAX）或 BUSY 折算 Conflict 交外层重试。
    async fn start_once(&self, input: &StartBuild) -> Result<BuildRow, StoreError> {
        let now = now_ms();
        let snapshot =
            serde_json::to_string(&input.snapshot).map_err(StoreError::DefinitionJson)?;
        let mut tx = self.pool.begin().await?;

        let max: Option<i64> = sqlx::query_scalar(
            "SELECT MAX(number) FROM builds WHERE project_id = ? AND pipeline_name = ?",
        )
        .bind(input.project_id)
        .bind(&input.pipeline_name)
        .fetch_optional(&mut *tx)
        .await?;
        let number = max.unwrap_or(0) + 1;

        let result = sqlx::query(
            "INSERT INTO builds
                (project_id, pipeline_name, number, status, trigger, trigger_detail,
                 attempt, snapshot, updated_at, data_backend)
             VALUES (?, ?, ?, 'queued', ?, ?, 1, ?, ?, ?)",
        )
        .bind(input.project_id)
        .bind(&input.pipeline_name)
        .bind(number)
        .bind(input.trigger.as_str())
        .bind(&input.trigger_detail)
        .bind(&snapshot)
        .bind(now)
        .bind(input.data_backend.as_str())
        .execute(&mut *tx)
        .await;

        let result = match result {
            Ok(result) => result,
            Err(e) if is_unique_violation(&e) || is_busy(&e) => {
                tx.rollback().await?;
                return Err(StoreError::Conflict("并发构建号竞争".into()));
            }
            Err(e) => return Err(e.into()),
        };

        tx.commit().await?;
        Ok(BuildRow {
            id: result.last_insert_rowid(),
            project_id: input.project_id,
            pipeline_name: input.pipeline_name.clone(),
            number,
            status: BuildStatus::Queued,
            trigger: input.trigger,
            trigger_detail: input.trigger_detail.clone(),
            attempt: 1,
            snapshot,
            data_backend: Some(input.data_backend),
            started_at: None,
            finished_at: None,
            cancelled_at: None,
            updated_at: now,
        })
    }

    /// 状态迁移（条件更新，终态吸收）：queued/running → 目标状态。
    ///
    /// 只有进 running 才记 `started_at`（首次运行时刻，已有时保留）；
    /// 排队中直接取消/失败的构建不落开始时刻（Spec B2c §2：started_at
    /// 即 queued→running 时刻）。进终态记 `finished_at`；Cancelled 另记
    /// `cancelled_at`。已是终态或行不存在返回 `false`（调用侧 404 / 状态
    /// 竞态裁决）。
    pub async fn transition(&self, id: i64, to: BuildStatus, now: i64) -> Result<bool, StoreError> {
        Ok(self.transition_with_terminal(id, to, now).await?.changed)
    }

    /// 与 [`Self::transition`] 同一条件更新，并返回本次终态更新的耗时。
    /// 调用侧可据此只在成功迁入终态时记录指标。
    pub async fn transition_with_terminal(
        &self,
        id: i64,
        to: BuildStatus,
        now: i64,
    ) -> Result<BuildTransition, StoreError> {
        let finished = to.is_terminal().then_some(now);
        let cancelled = (to == BuildStatus::Cancelled).then_some(now);
        let started = (to == BuildStatus::Running).then_some(now);
        // RETURNING started_at（COALESCE 后的实际值）：只有条件更新命中
        // 且进入终态时才返回耗时，重复终态请求不会再次产生记录机会。
        let row: Option<(i64, Option<i64>)> = sqlx::query_as(
            "UPDATE builds
             SET status = ?, started_at = COALESCE(started_at, ?),
                 finished_at = ?, cancelled_at = ?, updated_at = ?
             WHERE id = ? AND status IN ('queued', 'running')
             RETURNING id, started_at",
        )
        .bind(to.as_str())
        .bind(started)
        .bind(finished)
        .bind(cancelled)
        .bind(now)
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(BuildTransition {
            changed: row.is_some(),
            terminal_duration_ms: row.and_then(|(_, started_at)| {
                to.is_terminal()
                    .then(|| started_at.map(|s| now - s).unwrap_or(0))
            }),
        })
    }

    /// FIFO 放行（ADR-0006：同 pipeline 同时只跑一条，后来者排队）：
    /// 单条 UPDATE 内「无运行中构建且存在排队者」→ 提升号最小的排队者
    /// 进 running（记 started_at、清终态时间戳）。原子裁决：并发调度循环
    /// 各自调用，恰一个赢家（写事务串行 + NOT EXISTS 读已提交态），其余
    /// 返回 `None`。engine 的 drive 与 sched 循环共用此缝。
    pub async fn promote_oldest_if_idle(
        &self,
        project_id: i64,
        pipeline_name: &str,
        now: i64,
    ) -> Result<Option<BuildRow>, StoreError> {
        let row = sqlx::query_as::<_, BuildTuple>(
            "UPDATE builds
             SET status = 'running', started_at = COALESCE(started_at, ?),
                 finished_at = NULL, cancelled_at = NULL, updated_at = ?
             WHERE id = (
                 SELECT id FROM builds
                 WHERE project_id = ? AND pipeline_name = ? AND status = 'queued'
                 ORDER BY number LIMIT 1
             )
             AND NOT EXISTS (
                 SELECT 1 FROM builds
                 WHERE project_id = ? AND pipeline_name = ? AND status = 'running'
             )
             RETURNING id, project_id, pipeline_name, number, status, trigger, trigger_detail,
                       attempt, snapshot, started_at, finished_at, cancelled_at, updated_at, data_backend",
        )
        .bind(now)
        .bind(now)
        .bind(project_id)
        .bind(pipeline_name)
        .bind(project_id)
        .bind(pipeline_name)
        .fetch_optional(&self.pool)
        .await?;
        row.map(from_tuple).transpose()
    }

    /// 同 pipeline 正在运行的构建（FIFO 判「同时只跑一条」；没有返回 `None`）。
    pub async fn running_build(
        &self,
        project_id: i64,
        pipeline_name: &str,
    ) -> Result<Option<BuildRow>, StoreError> {
        let row = sqlx::query_as::<_, BuildTuple>(
            "SELECT id, project_id, pipeline_name, number, status, trigger, trigger_detail,
                    attempt, snapshot, started_at, finished_at, cancelled_at, updated_at, data_backend
             FROM builds
             WHERE project_id = ? AND pipeline_name = ? AND status = 'running'
             ORDER BY number LIMIT 1",
        )
        .bind(project_id)
        .bind(pipeline_name)
        .fetch_optional(&self.pool)
        .await?;
        row.map(from_tuple).transpose()
    }

    /// 同 pipeline 号最小的排队构建（FIFO 队列头；没有返回 `None`）。
    pub async fn oldest_queued(
        &self,
        project_id: i64,
        pipeline_name: &str,
    ) -> Result<Option<BuildRow>, StoreError> {
        let row = sqlx::query_as::<_, BuildTuple>(
            "SELECT id, project_id, pipeline_name, number, status, trigger, trigger_detail,
                    attempt, snapshot, started_at, finished_at, cancelled_at, updated_at, data_backend
             FROM builds
             WHERE project_id = ? AND pipeline_name = ? AND status = 'queued'
             ORDER BY number LIMIT 1",
        )
        .bind(project_id)
        .bind(pipeline_name)
        .fetch_optional(&self.pool)
        .await?;
        row.map(from_tuple).transpose()
    }

    /// 从失败任务重跑（同号延续，ADR-0006 / Spec B2c §7 `mode=from_failed`）：
    /// attempt+1、状态回 queued、清终态时间戳；快照与触发上下文保留（重跑
    /// 仍在「构建 #N 当时」语义下）。可重跑的终态为 failed/cancelled/timeout
    /// ——取消/超时构建同样有已成功任务值得按同号续跑；succeeded 与运行中
    /// 不可重跑。构建不存在或不可重跑返回 `None`。
    pub async fn rerun_from_failed(&self, id: i64) -> Result<Option<BuildRow>, StoreError> {
        let now = now_ms();
        let result = sqlx::query(
            "UPDATE builds
             SET attempt = attempt + 1, status = 'queued',
                 started_at = NULL, finished_at = NULL, cancelled_at = NULL,
                 updated_at = ?
             WHERE id = ? AND status IN ('failed', 'cancelled', 'timeout')",
        )
        .bind(now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 0 {
            return Ok(None);
        }
        self.get(id).await
    }

    /// fail-fast 级联（ADR-0006）：一事务内——同阶段非终态任务 → cancelled、
    /// 后续阶段 queued 任务 → skipped、构建 → failed。running/unknown 的
    /// 同阶段任务也直接置 cancelled（挂起的通道取消随 grpc 批次补发）。
    pub async fn fail_fast_cascade(
        &self,
        build_id: i64,
        failed_stage_index: i32,
        now: i64,
    ) -> Result<(), StoreError> {
        self.fail_fast_cascade_with_terminal(build_id, failed_stage_index, now)
            .await?;
        Ok(())
    }

    /// 与 [`Self::fail_fast_cascade`] 同一事务，并返回本次进入 failed 的耗时。
    /// 未命中条件更新时返回 `None`；事务提交成功后才返回给调用侧。
    pub async fn fail_fast_cascade_with_terminal(
        &self,
        build_id: i64,
        failed_stage_index: i32,
        now: i64,
    ) -> Result<Option<i64>, StoreError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE jobs
             SET status = 'cancelled', finished_at = ?,
                 unknown_at = NULL, waiting_detail = NULL
             WHERE build_id = ? AND stage_index = ?
               AND status IN ('queued', 'running', 'unknown')",
        )
        .bind(now)
        .bind(build_id)
        .bind(failed_stage_index)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE jobs
             SET status = 'skipped', finished_at = ?,
                 unknown_at = NULL, waiting_detail = NULL
             WHERE build_id = ? AND stage_index > ?
               AND status IN ('queued', 'running', 'unknown')",
        )
        .bind(now)
        .bind(build_id)
        .bind(failed_stage_index)
        .execute(&mut *tx)
        .await?;
        // 构建 → failed：条件更新唯一命中一次（终态吸收）。
        let row: Option<(i64, Option<i64>)> = sqlx::query_as(
            "UPDATE builds SET status = 'failed', finished_at = ?, updated_at = ?
             WHERE id = ? AND status IN ('queued', 'running')
             RETURNING id, started_at",
        )
        .bind(now)
        .bind(now)
        .bind(build_id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(row.map(|(_, started_at)| started_at.map(|s| now - s).unwrap_or(0)))
    }

    /// 按行 id 取构建；不存在返回 `None`。
    pub async fn get(&self, id: i64) -> Result<Option<BuildRow>, StoreError> {
        let row = sqlx::query_as::<_, BuildTuple>(
            "SELECT id, project_id, pipeline_name, number, status, trigger, trigger_detail,
                    attempt, snapshot, started_at, finished_at, cancelled_at, updated_at, data_backend
             FROM builds WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(from_tuple).transpose()
    }

    /// 全部非终态构建（queued/running——启动重建的 drive 输入面，ADR-0008：
    /// 重启从库重建调度状态）。
    pub async fn non_terminal(&self) -> Result<Vec<BuildRow>, StoreError> {
        let rows = sqlx::query_as::<_, BuildTuple>(
            "SELECT id, project_id, pipeline_name, number, status, trigger, trigger_detail,
                    attempt, snapshot, started_at, finished_at, cancelled_at, updated_at, data_backend
             FROM builds WHERE status IN ('queued', 'running') ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(from_tuple).collect()
    }

    /// 按 (project, pipeline, number) 取构建；不存在返回 `None`（REST 详情
    /// 寻径——构建号 per-pipeline，须带 pipeline_name 唯一定位）。
    pub async fn get_by_number(
        &self,
        project_id: i64,
        pipeline_name: &str,
        number: i64,
    ) -> Result<Option<BuildRow>, StoreError> {
        let row = sqlx::query_as::<_, BuildTuple>(
            "SELECT id, project_id, pipeline_name, number, status, trigger, trigger_detail,
                    attempt, snapshot, started_at, finished_at, cancelled_at, updated_at, data_backend
             FROM builds WHERE project_id = ? AND pipeline_name = ? AND number = ?",
        )
        .bind(project_id)
        .bind(pipeline_name)
        .bind(number)
        .fetch_optional(&self.pool)
        .await?;
        row.map(from_tuple).transpose()
    }

    /// 项目的构建列表（按号倒序，REST 列表面形态）。
    pub async fn list_by_project(&self, project_id: i64) -> Result<Vec<BuildRow>, StoreError> {
        let rows = sqlx::query_as::<_, BuildTuple>(
            "SELECT id, project_id, pipeline_name, number, status, trigger, trigger_detail,
                    attempt, snapshot, started_at, finished_at, cancelled_at, updated_at, data_backend
             FROM builds WHERE project_id = ? ORDER BY number DESC",
        )
        .bind(project_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(from_tuple).collect()
    }

    /// 项目的某 pipeline 构建列表分页（按号倒序，REST 列表面 + 状态过滤，
    /// 票 B2c-T5）。`status` 为 `None` 时不过滤；`limit`/`offset` 由调用侧校验
    /// （page/limit 归一化）。运行时查询（非 `query!` 宏，不动 `.sqlx`）；
    /// `status` 取自枚举 `as_str()`，无注入面。
    pub async fn list_page(
        &self,
        project_id: i64,
        pipeline_name: &str,
        status: Option<BuildStatus>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<BuildRow>, StoreError> {
        let rows =
            match status {
                Some(status) => sqlx::query_as::<_, BuildTuple>(
                    "SELECT id, project_id, pipeline_name, number, status, trigger, trigger_detail,
                        attempt, snapshot, started_at, finished_at, cancelled_at, updated_at, data_backend
                 FROM builds
                 WHERE project_id = ? AND pipeline_name = ? AND status = ?
                 ORDER BY number DESC LIMIT ? OFFSET ?",
                )
                .bind(project_id)
                .bind(pipeline_name)
                .bind(status.as_str())
                .bind(limit)
                .bind(offset)
                .fetch_all(&self.pool)
                .await?,
                None => sqlx::query_as::<_, BuildTuple>(
                    "SELECT id, project_id, pipeline_name, number, status, trigger, trigger_detail,
                        attempt, snapshot, started_at, finished_at, cancelled_at, updated_at, data_backend
                 FROM builds
                 WHERE project_id = ? AND pipeline_name = ?
                 ORDER BY number DESC LIMIT ? OFFSET ?",
                )
                .bind(project_id)
                .bind(pipeline_name)
                .bind(limit)
                .bind(offset)
                .fetch_all(&self.pool)
                .await?,
            };
        rows.into_iter().map(from_tuple).collect()
    }

    /// 项目某 pipeline 构建总数（可选状态过滤；REST 列表分页的 total，
    /// 票 B2c-T5）。
    pub async fn count_by_project(
        &self,
        project_id: i64,
        pipeline_name: &str,
        status: Option<BuildStatus>,
    ) -> Result<i64, StoreError> {
        let count: i64 = match status {
            Some(status) => {
                sqlx::query_scalar(
                    "SELECT COUNT(*) FROM builds
                 WHERE project_id = ? AND pipeline_name = ? AND status = ?",
                )
                .bind(project_id)
                .bind(pipeline_name)
                .bind(status.as_str())
                .fetch_one(&self.pool)
                .await?
            }
            None => {
                sqlx::query_scalar(
                    "SELECT COUNT(*) FROM builds WHERE project_id = ? AND pipeline_name = ?",
                )
                .bind(project_id)
                .bind(pipeline_name)
                .fetch_one(&self.pool)
                .await?
            }
        };
        Ok(count)
    }

    /// 项目范围构建列表分页（跨 pipeline，按最近更新时间倒序）。
    /// `pipeline`/`status` 为可选过滤；`id DESC` 是同毫秒记录的稳定次序，
    /// 也能区分不同 pipeline 的相同构建号及同号重跑。
    pub async fn list_project_page(
        &self,
        project_id: i64,
        pipeline: Option<&str>,
        status: Option<BuildStatus>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<BuildRow>, StoreError> {
        let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
            "SELECT id, project_id, pipeline_name, number, status, trigger, trigger_detail, \
                    attempt, snapshot, started_at, finished_at, cancelled_at, updated_at, data_backend \
             FROM builds WHERE project_id = ",
        );
        query.push_bind(project_id);
        if let Some(pipeline) = pipeline {
            query.push(" AND pipeline_name = ").push_bind(pipeline);
        }
        if let Some(status) = status {
            query.push(" AND status = ").push_bind(status.as_str());
        }
        query
            .push(" ORDER BY updated_at DESC, builds.id DESC LIMIT ")
            .push_bind(limit)
            .push(" OFFSET ")
            .push_bind(offset);
        let rows = query
            .build_query_as::<BuildTuple>()
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(from_tuple).collect()
    }

    /// 项目范围构建总数（与 [`Self::list_project_page`] 的过滤条件一致）。
    pub async fn count_project(
        &self,
        project_id: i64,
        pipeline: Option<&str>,
        status: Option<BuildStatus>,
    ) -> Result<i64, StoreError> {
        let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
            "SELECT COUNT(*) FROM builds WHERE project_id = ",
        );
        query.push_bind(project_id);
        if let Some(pipeline) = pipeline {
            query.push(" AND pipeline_name = ").push_bind(pipeline);
        }
        if let Some(status) = status {
            query.push(" AND status = ").push_bind(status.as_str());
        }
        Ok(query
            .build_query_scalar::<i64>()
            .fetch_one(&self.pool)
            .await?)
    }
}

/// builds 行元组（列形态唯一收敛点，免逐查询散落 `Row::get`）。
type BuildTuple = (
    i64,            // id
    i64,            // project_id
    String,         // pipeline_name
    i64,            // number
    String,         // status
    String,         // trigger
    String,         // trigger_detail
    i32,            // attempt
    String,         // snapshot
    Option<i64>,    // started_at
    Option<i64>,    // finished_at
    Option<i64>,    // cancelled_at
    i64,            // updated_at
    Option<String>, // data_backend
);

/// 手工行映射（未知状态取值视为库损坏，与 ScmType 同纪律）。
fn from_tuple(row: BuildTuple) -> Result<BuildRow, StoreError> {
    Ok(BuildRow {
        id: row.0,
        project_id: row.1,
        pipeline_name: row.2,
        number: row.3,
        status: BuildStatus::parse(&row.4)?,
        trigger: TriggerSource::parse(&row.5)?,
        trigger_detail: row.6,
        attempt: row.7,
        snapshot: row.8,
        data_backend: row.13.as_deref().map(BuildDataBackend::parse).transpose()?,
        started_at: row.9,
        finished_at: row.10,
        cancelled_at: row.11,
        updated_at: row.12,
    })
}
