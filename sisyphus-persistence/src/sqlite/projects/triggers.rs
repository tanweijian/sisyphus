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

use sqlx::SqlitePool;

use super::{StoreError, is_unique_violation, now_ms};

pub use sisyphus_storage::projects::triggers::{TriggerInput, TriggerKind, TriggerRow};

/// 触发器 repo：建 / 启停与改配置 / 基线 / 探测历史 / 扫表。
#[derive(Debug, Clone)]
pub struct TriggerRepo {
    pool: SqlitePool,
}

impl TriggerRepo {
    /// 以连接池构造。
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 建触发器。poll 触发器创建即记基线但不触发（ADR-0016：配置变更≠
    /// 代码变更），基线由调用侧探测后经 [`Self::record_baseline`] 写入。
    /// 同 (project, pipeline, kind) 已存在返回 [`StoreError::Unique`]。
    pub async fn create(&self, input: TriggerInput) -> Result<TriggerRow, StoreError> {
        let now = now_ms();
        let result = sqlx::query(
            "INSERT INTO triggers
                (project_id, pipeline_name, kind, spec, enabled, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(input.project_id)
        .bind(&input.pipeline_name)
        .bind(input.kind.as_str())
        .bind(&input.spec)
        .bind(input.enabled)
        .bind(now)
        .bind(now)
        .execute(&self.pool)
        .await;
        let result = match result {
            Ok(result) => result,
            Err(e) if is_unique_violation(&e) => {
                return Err(StoreError::Unique(format!(
                    "触发器已存在：{}:{}",
                    input.pipeline_name,
                    input.kind.as_str(),
                )));
            }
            Err(e) => return Err(e.into()),
        };
        self.get(result.last_insert_rowid())
            .await
            .map(|row| row.expect("刚插入的行必存在"))
    }

    /// 改配置与启停（PATCH 语义：调用侧传目标值，None 表示不动）。
    /// 返回 false 表示触发器不存在。
    pub async fn update(
        &self,
        id: i64,
        spec: Option<&str>,
        enabled: Option<bool>,
    ) -> Result<bool, StoreError> {
        let now = now_ms();
        let result = sqlx::query(
            "UPDATE triggers SET spec = COALESCE(?, spec), enabled = COALESCE(?, enabled),
             updated_at = ? WHERE id = ?",
        )
        .bind(spec)
        .bind(enabled)
        .bind(now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 记录 poll 基线（创建/启用时调用；ADR-0016 基线不触发）。也刷
    /// last_probe_at（本次探测时点）。返回 false 表示触发器不存在。
    pub async fn record_baseline(
        &self,
        id: i64,
        commit: &str,
        probed_at: i64,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE triggers SET baseline_commit = ?, last_probe_at = ?,
             last_probe_error = NULL, updated_at = ? WHERE id = ?",
        )
        .bind(commit)
        .bind(probed_at)
        .bind(now_ms())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 记录一次探测结果：成功（`error` 为 None）清空历史错误、失败记入
    /// （继续按节奏重试、不自动禁用——ADR-0016）。返回 false 表示触发器
    /// 不存在。
    pub async fn record_probe(
        &self,
        id: i64,
        probed_at: i64,
        error: Option<&str>,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE triggers SET last_probe_at = ?, last_probe_error = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(probed_at)
        .bind(error)
        .bind(now_ms())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 重置 poll 基线与探测历史：清空 `baseline_commit` / `last_probe_at` /
    /// `last_probe_error`（全置 NULL）。启用触发器时调用（ADR-0016「启用时记
    /// 基线不触发」：下次探测见 baseline 缺失 → 记当前 head 作基线、不触发；
    /// 禁用期间落地的提交随基线一并吸收、不补触发）。返回 false 表示触发器
    /// 不存在。
    pub async fn reset_baseline(&self, id: i64) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE triggers SET baseline_commit = NULL, last_probe_at = NULL,
             last_probe_error = NULL, updated_at = ? WHERE id = ?",
        )
        .bind(now_ms())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 某项目 pipeline 的触发器清单（cron/poll 各一；按类型排序输出稳定）。
    pub async fn list_by_pipeline(
        &self,
        project_id: i64,
        pipeline_name: &str,
    ) -> Result<Vec<TriggerRow>, StoreError> {
        let rows = sqlx::query_as::<_, TriggerTuple>(
            "SELECT id, project_id, pipeline_name, kind, spec, enabled, baseline_commit,
                    last_probe_at, last_probe_error, created_at, updated_at
             FROM triggers WHERE project_id = ? AND pipeline_name = ?
             ORDER BY kind",
        )
        .bind(project_id)
        .bind(pipeline_name)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(trigger_from_row).collect()
    }

    /// 启用的触发器全集（trigger 模块扫表：cron 按表达式匹配当前时刻、
    /// poll 按项目节奏轮询）。
    pub async fn list_enabled(&self) -> Result<Vec<TriggerRow>, StoreError> {
        let rows = sqlx::query_as::<_, TriggerTuple>(
            "SELECT id, project_id, pipeline_name, kind, spec, enabled, baseline_commit,
                    last_probe_at, last_probe_error, created_at, updated_at
             FROM triggers WHERE enabled = 1 ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(trigger_from_row).collect()
    }

    /// 按行 id 取触发器；不存在返回 `None`。
    pub async fn get(&self, id: i64) -> Result<Option<TriggerRow>, StoreError> {
        let row = sqlx::query_as::<_, TriggerTuple>(
            "SELECT id, project_id, pipeline_name, kind, spec, enabled, baseline_commit,
                    last_probe_at, last_probe_error, created_at, updated_at
             FROM triggers WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(trigger_from_row).transpose()
    }

    /// 按 (project, pipeline, kind) 取触发器；不存在返回 `None`（REST 寻径）。
    pub async fn get_by_key(
        &self,
        project_id: i64,
        pipeline_name: &str,
        kind: TriggerKind,
    ) -> Result<Option<TriggerRow>, StoreError> {
        let row = sqlx::query_as::<_, TriggerTuple>(
            "SELECT id, project_id, pipeline_name, kind, spec, enabled, baseline_commit,
                    last_probe_at, last_probe_error, created_at, updated_at
             FROM triggers
             WHERE project_id = ? AND pipeline_name = ? AND kind = ?",
        )
        .bind(project_id)
        .bind(pipeline_name)
        .bind(kind.as_str())
        .fetch_optional(&self.pool)
        .await?;
        row.map(trigger_from_row).transpose()
    }
}

/// triggers 行元组（列形态唯一收敛点，免逐查询散落 `Row::get`）。
type TriggerTuple = (
    i64,            // id
    i64,            // project_id
    String,         // pipeline_name
    String,         // kind
    String,         // spec
    bool,           // enabled
    Option<String>, // baseline_commit
    Option<i64>,    // last_probe_at
    Option<String>, // last_probe_error
    i64,            // created_at
    i64,            // updated_at
);

/// 手工行映射（未知状态取值视为库损坏，与 ScmType 同纪律）。
fn trigger_from_row(row: TriggerTuple) -> Result<TriggerRow, StoreError> {
    Ok(TriggerRow {
        id: row.0,
        project_id: row.1,
        pipeline_name: row.2,
        kind: TriggerKind::parse(&row.3)?,
        spec: row.4,
        enabled: row.5,
        baseline_commit: row.6,
        last_probe_at: row.7,
        last_probe_error: row.8,
        created_at: row.9,
        updated_at: row.10,
    })
}
