//! SQLite Agent registration, heartbeat, dispatch eligibility, and upgrade instructions.

pub use sisyphus_storage::agents::registry::{
    AgentDiskUsage, AgentRow, AgentVersion, NewAgent, PendingUpgrade, VolumeUsage,
};
use sisyphus_storage::database::{StoreError, now_ms};
use sqlx::SqlitePool;

fn is_unique_violation(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(|error| error.is_unique_violation())
}
/// SQLite Agent repository backed by the business migration schema.
#[derive(Debug, Clone)]
pub struct AgentRepo {
    pool: SqlitePool,
    /// Server 版本（N-1 窗口判定基准；默认即 `sisyphus_proto::version::VERSION`，
    /// 全程不变——同版本成对发布，ADR-0010）。持有在 repo 以免
    /// [`Self::match_candidates`] 等过滤面反复传参。
    server_version: AgentVersion,
}

impl AgentRepo {
    /// Agent status and capacity values consumed by overview and metrics snapshots.
    pub async fn snapshot_stats(
        &self,
    ) -> Result<sisyphus_storage::snapshot::AgentStats, StoreError> {
        let rows = self.list().await?;
        let mut stats = sisyphus_storage::snapshot::AgentStats {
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
                if !row.disabled
                    && (row.mid_upgrade() || row.version_incompatible(&self.server_version)?)
                {
                    stats.has_draining_incompatible = true;
                }
            } else if !row.disabled {
                stats.has_offline = true;
            }
        }
        Ok(stats)
    }

    /// Assemble from the transitional SQLite bundle without exposing a driver pool to Server.
    pub fn from_bundle(bundle: &sisyphus_storage::bundle::StoreBundle) -> Self {
        Self::new(bundle.sqlite_pool_compat().clone())
    }

    /// 以连接池构造（Server 版本取当前发行 `sisyphus_proto::version::VERSION`；
    /// 版本是编译期常量、运行期不变，故默认即正确，无需调用侧传参）。
    pub fn new(pool: SqlitePool) -> Self {
        Self {
            server_version: AgentVersion::server(),
            pool,
        }
    }

    /// Server 版本（调度/派生面的 N-1 窗口基准）。
    pub fn server_version(&self) -> AgentVersion {
        self.server_version
    }

    /// 建 Agent 条目（离线、未禁用）；名称撞唯一约束返回
    /// [`StoreError::Unique`]。
    pub async fn create(&self, input: NewAgent) -> Result<AgentRow, StoreError> {
        let now = now_ms();
        let result = sqlx::query(
            "INSERT INTO agents
                (name, token_hash, system_labels, custom_labels, max_concurrency,
                 online, disabled, register_code_hash, register_code_expires_at,
                 created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, 0, 0, ?, ?, ?, ?)",
        )
        .bind(&input.name)
        .bind(&input.token_hash)
        .bind(&input.system_labels)
        .bind(&input.custom_labels)
        .bind(input.max_concurrency)
        .bind(&input.register_code_hash)
        .bind(input.register_code_expires_at)
        .bind(now)
        .bind(now)
        .execute(&self.pool)
        .await;
        let result = match result {
            Ok(result) => result,
            Err(e) if is_unique_violation(&e) => {
                return Err(StoreError::Unique(format!(
                    "Agent 名已存在：{}",
                    input.name
                )));
            }
            Err(e) => return Err(e.into()),
        };
        self.get(result.last_insert_rowid())
            .await
            .map(|row| row.expect("刚插入的行必存在"))
    }

    /// 启停（disabled=1 即踢线：不匹配任务；token 仍在表，吊销语义由调用
    /// 侧按「停用即无效」执行）。返回 false 表示 Agent 不存在。
    pub async fn set_disabled(&self, id: i64, disabled: bool) -> Result<bool, StoreError> {
        let result = sqlx::query("UPDATE agents SET disabled = ?, updated_at = ? WHERE id = ?")
            .bind(disabled)
            .bind(now_ms())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 编辑槽位与自定义标签（UI 维护面；PATCH 语义由调用侧传目标值）。
    /// 返回 false 表示 Agent 不存在。
    pub async fn update_spec(
        &self,
        id: i64,
        max_concurrency: i32,
        custom_labels: &str,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE agents SET max_concurrency = ?, custom_labels = ?, updated_at = ? WHERE id = ?",
        )
        .bind(max_concurrency)
        .bind(custom_labels)
        .bind(now_ms())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 上线（注册/心跳首次确认）：置 online、刷 last_seen、更新系统标签
    /// 与建议并发（注册/心跳上报的 os/arch/container 事实）。系统标签为
    /// 事实面：整组替换（调用侧负责组装当前探测结果）。
    pub async fn mark_online(
        &self,
        id: i64,
        system_labels: &str,
        suggested_concurrency: Option<i32>,
        seen_at: i64,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE agents
             SET online = 1, system_labels = ?, last_seen_at = ?,
                 max_concurrency = COALESCE(?, max_concurrency), updated_at = ?
             WHERE id = ? AND disabled = 0",
        )
        .bind(system_labels)
        .bind(seen_at)
        .bind(suggested_concurrency)
        .bind(now_ms())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 心跳上报：刷在线与 last_seen、整组替换系统标签（连接面事实，随每
    /// 次心跳重写保持最新）、落磁盘占用（首次上报即写入，之后随心跳覆盖；
    /// 上报 `None` 不清旧值）。停用即踢线：`disabled` Agent 的心跳不生效
    /// （返回 false，通道面据此断开——与认证面同纪律，不等待下次连接受拒）。
    pub async fn heartbeat(
        &self,
        id: i64,
        system_labels: &str,
        disk_usage: Option<&str>,
        seen_at: i64,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE agents
             SET online = 1, system_labels = ?, last_seen_at = ?,
                 disk_usage = COALESCE(?, disk_usage), updated_at = ?
             WHERE id = ? AND disabled = 0",
        )
        .bind(system_labels)
        .bind(seen_at)
        .bind(disk_usage)
        .bind(now_ms())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 离线（心跳超时判定）：置 online=0、刷 last_seen。运行中任务由
    /// sched 转 unknown，Agent 侧继续跑（ADR-0008 离线不判死）。
    pub async fn mark_offline(&self, id: i64, at: i64) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE agents SET online = 0, last_seen_at = ?, updated_at = ? WHERE id = ?",
        )
        .bind(at)
        .bind(now_ms())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 认证面：按 token 哈希取未停用 Agent（停用即踢线：认证失败）。
    /// 不存在或已停用返回 `None`（与「行不存在」不可区分，一律拒连）。
    pub async fn find_active_by_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<AgentRow>, StoreError> {
        let row = sqlx::query_as::<_, AgentRowTuple>(
            "SELECT id, name, token_hash, system_labels, custom_labels, max_concurrency,
                    online, disabled, last_seen_at, disk_usage, register_code_hash,
                    register_code_used, register_code_expires_at, agent_version, upgrade_phase,
                    upgrade_error, pending_upgrade, created_at, updated_at
             FROM agents WHERE token_hash = ? AND disabled = 0",
        )
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await?;
        row.map(agent_row_from_tuple).transpose()
    }

    /// 注册码换 token 流程的查行面（票 #57）：按注册码哈希取 Agent——含
    /// 一次性/有效期/停用裁决所需的全部字段，由调用侧（REST 面）裁决并
    /// 调 [`Self::redeem_register_code`] 原子置已用。不存在返回 `None`
    /// （无效注册码）。
    pub async fn find_by_register_code(
        &self,
        code_hash: &str,
    ) -> Result<Option<AgentRow>, StoreError> {
        let row = sqlx::query_as::<_, AgentRowTuple>(
            "SELECT id, name, token_hash, system_labels, custom_labels, max_concurrency,
                    online, disabled, last_seen_at, disk_usage, register_code_hash,
                    register_code_used, register_code_expires_at, agent_version, upgrade_phase,
                    upgrade_error, pending_upgrade, created_at, updated_at
             FROM agents WHERE register_code_hash = ?",
        )
        .bind(code_hash)
        .fetch_optional(&self.pool)
        .await?;
        row.map(agent_row_from_tuple).transpose()
    }

    /// 兑码（票 #57）：原子换 token + 注册码置已用——一次性语义的并发闸，
    /// 且把「未停用 + 未过期」并入条件（防读后写前的 TOCTOU：读到的行在
    /// 兑码瞬间已被停用/过期仍成功换 token）。`WHERE register_code_used = 0`
    /// 保证并发双换只有一个成功（另一个 rows_affected = 0 → 调用侧回 409
    /// 「已使用」）。返回 false 表示兑码被抢（另一请求先兑）、Agent 已停用
    /// 或注册码已过期（调用侧按语义回错）。
    pub async fn redeem_register_code(
        &self,
        id: i64,
        new_token_hash: &str,
        now: i64,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE agents
             SET token_hash = ?, register_code_used = 1, updated_at = ?
             WHERE id = ?
               AND register_code_used = 0
               AND disabled = 0
               AND (register_code_expires_at IS NULL OR register_code_expires_at > ?)",
        )
        .bind(new_token_hash)
        .bind(now_ms())
        .bind(id)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 全部 Agent（管理面清单；按名排序输出稳定）。
    pub async fn list(&self) -> Result<Vec<AgentRow>, StoreError> {
        let rows = sqlx::query_as::<_, AgentRowTuple>(
            "SELECT id, name, token_hash, system_labels, custom_labels, max_concurrency,
                    online, disabled, last_seen_at, disk_usage, register_code_hash,
                    register_code_used, register_code_expires_at, agent_version, upgrade_phase,
                    upgrade_error, pending_upgrade, created_at, updated_at
             FROM agents ORDER BY name",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(agent_row_from_tuple).collect()
    }

    /// 在线 Agent（心跳超时扫描的输入面；按名排序输出稳定）。
    /// 在线判定：45s 无心跳判离线由扫描侧（`grpc` 面 sweep）以
    /// `last_seen_at` 裁决，本方法只列「当前在线」行。
    pub async fn list_online(&self) -> Result<Vec<AgentRow>, StoreError> {
        let rows = sqlx::query_as::<_, AgentRowTuple>(
            "SELECT id, name, token_hash, system_labels, custom_labels, max_concurrency,
                    online, disabled, last_seen_at, disk_usage, register_code_hash,
                    register_code_used, register_code_expires_at, agent_version, upgrade_phase,
                    upgrade_error, pending_upgrade, created_at, updated_at
             FROM agents WHERE online = 1 ORDER BY name",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(agent_row_from_tuple).collect()
    }

    /// 按行 id 取 Agent；不存在返回 `None`。
    pub async fn get(&self, id: i64) -> Result<Option<AgentRow>, StoreError> {
        let row = sqlx::query_as::<_, AgentRowTuple>(
            "SELECT id, name, token_hash, system_labels, custom_labels, max_concurrency,
                    online, disabled, last_seen_at, disk_usage, register_code_hash,
                    register_code_used, register_code_expires_at, agent_version, upgrade_phase,
                    upgrade_error, pending_upgrade, created_at, updated_at
             FROM agents WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(agent_row_from_tuple).transpose()
    }

    /// 按名取 Agent（管理面寻径；不存在返回 `None`）。
    pub async fn get_by_name(&self, name: &str) -> Result<Option<AgentRow>, StoreError> {
        let row = sqlx::query_as::<_, AgentRowTuple>(
            "SELECT id, name, token_hash, system_labels, custom_labels, max_concurrency,
                    online, disabled, last_seen_at, disk_usage, register_code_hash,
                    register_code_used, register_code_expires_at, agent_version, upgrade_phase,
                    upgrade_error, pending_upgrade, created_at, updated_at
             FROM agents WHERE name = ?",
        )
        .bind(name)
        .fetch_optional(&self.pool)
        .await?;
        row.map(agent_row_from_tuple).transpose()
    }

    /// 槽位判定：Agent 在线 + 未停用 + 在途任务（running/unknown）少于
    /// max_concurrency（ADR-0008：Server 端中心化计数，含在途下发）。
    /// 在途计数复用 [`crate::execution::jobs::JobRepo::active_by_agent`]——槽位
    /// 语义单点收敛，不另写 SQL。
    pub async fn has_slots(&self, id: i64) -> Result<bool, StoreError> {
        let Some(agent) = self.get(id).await? else {
            return Ok(false);
        };
        if !agent.online || agent.disabled {
            return Ok(false);
        }
        if sisyphus_storage::logs::agent_log_buffers::latest(&self.pool, id)
            .await?
            .is_some_and(|usage| usage.pressured)
        {
            return Ok(false);
        }
        let active = sisyphus_storage::execution::jobs::JobRepo::new(self.pool.clone())
            .active_by_agent(id)
            .await?;
        Ok(active < agent.max_concurrency as i64)
    }

    /// 标签 AND 全集匹配：job 要求全部命中即在线候选（ADR-0008 纯 AND
    /// 语义——容器任务调用侧已追加隐式容器标签；本方法不追加）。
    pub fn matches_tags(agent_labels: &[String], required: &[String]) -> bool {
        required
            .iter()
            .all(|tag| agent_labels.iter().any(|a| a == tag))
    }

    /// 为一项 job 的标签要求匹配 Agent（在线、未停用、非升级中、版本兼容、
    /// 有空槽、标签 AND 全集命中，取首个；无匹配返回 `None`——sched 标注
    /// 缺失标签无限等待，ADR-0008）。纯查询面，不落任何调度状态：下发与
    /// 槽位占用由 sched 在 ack 时落。
    pub async fn match_job(&self, required: &[String]) -> Result<Option<i64>, StoreError> {
        for agent in self.list().await? {
            if !agent.dispatchable(&self.server_version)? {
                continue;
            }
            if !self.has_slots(agent.id).await? {
                continue;
            }
            if Self::matches_tags(&agent.all_labels()?, required) {
                return Ok(Some(agent.id));
            }
        }
        Ok(None)
    }

    /// 为一项 job 匹配全部候选 Agent（在线、未停用、非升级中、版本兼容、
    /// 有空槽、标签 AND 全集命中；按名排序输出稳定——sched 匹配面）。
    /// `id` 传入时优先候选（下发失败重试同一 Agent，避免 flutter）。返回
    /// 有序 id 列表（可空——无匹配时 sched 据此标注缺失标签/等待原因）。
    ///
    /// 排空中（`mid_upgrade`）与版本不兼容（`version_incompatible`）Agent 不
    /// 进候选——ADR-0017「在线但不可派发」在调度层兑现：不派新任务，UI 另
    /// 由四态派生展示「排空/版本不兼容」。
    pub async fn match_candidates(
        &self,
        id: Option<i64>,
        required: &[String],
    ) -> Result<Vec<i64>, StoreError> {
        let mut matched = Vec::new();
        let mut preferred = None;
        for agent in self.list().await? {
            if !agent.dispatchable(&self.server_version)? {
                continue;
            }
            if !self.has_slots(agent.id).await? {
                continue;
            }
            if !Self::matches_tags(&agent.all_labels()?, required) {
                continue;
            }
            if Some(agent.id) == id {
                preferred = Some(agent.id);
            } else {
                matched.push(agent.id);
            }
        }
        if let Some(id) = preferred {
            matched.insert(0, id);
        }
        Ok(matched)
    }

    // -----------------------------------------------------------------------
    // 升级面（票 B5-T4，ADR-0017）：版本落库 / 升级状态 / 待补发指令。
    // 升级指令持久化 + 离线重连补发，与取消指令同机制（ADR-0008）。
    // -----------------------------------------------------------------------

    /// 落库握手版本（连接建立时；ADR-0017 版本进契约）。版本以 JSON 文本列
    /// 存储（与 disk_usage 同形态）。
    pub async fn set_agent_version(
        &self,
        id: i64,
        version: &AgentVersion,
    ) -> Result<bool, StoreError> {
        let json = serde_json::to_string(version).map_err(StoreError::DefinitionJson)?;
        let result =
            sqlx::query("UPDATE agents SET agent_version = ?, updated_at = ? WHERE id = ?")
                .bind(json)
                .bind(now_ms())
                .bind(id)
                .execute(&self.pool)
                .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 落库升级阶段（`UpgradeStatus` 上报时；phase 为 draining/downloading/
    /// swapping/restarting）。`error` 为失败原因（仅 fallback 路径有值，其余
    /// 传 None 保留旧值——`COALESCE` 不清空）。返回 false 表示 Agent 不存在。
    pub async fn set_upgrade_status(
        &self,
        id: i64,
        phase: &str,
        error: Option<&str>,
    ) -> Result<bool, StoreError> {
        let result =
            sqlx::query("UPDATE agents SET upgrade_phase = ?, upgrade_error = COALESCE(?, upgrade_error), updated_at = ? WHERE id = ?")
                .bind(phase)
                .bind(error)
                .bind(now_ms())
                .bind(id)
                .execute(&self.pool)
                .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 清升级状态（upgrade_phase/upgrade_error 置空）。升级成功（新进程重连
    /// 后版本已更新）与失败回退（fallback 报告后回到旧版本继续跑）两条路径
    /// 都经此回到「可派发」态。
    pub async fn clear_upgrade_state(&self, id: i64) -> Result<bool, StoreError> {
        let result =
            sqlx::query("UPDATE agents SET upgrade_phase = NULL, upgrade_error = NULL, updated_at = ? WHERE id = ?")
                .bind(now_ms())
                .bind(id)
                .execute(&self.pool)
                .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 记待补发升级指令（管理员下发时；在线即同时下发，离线则重连补发）。
    /// 返回 false 表示 Agent 不存在。
    pub async fn set_pending_upgrade(
        &self,
        id: i64,
        cmd: &PendingUpgrade,
    ) -> Result<bool, StoreError> {
        let json = serde_json::to_string(cmd).map_err(StoreError::DefinitionJson)?;
        let result =
            sqlx::query("UPDATE agents SET pending_upgrade = ?, updated_at = ? WHERE id = ?")
                .bind(json)
                .bind(now_ms())
                .bind(id)
                .execute(&self.pool)
                .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 清待补发升级指令（收到首条 `UpgradeStatus` 回执即清——指令已送达并被
    /// Agent 接收执行，不再补发，避免对正在升级的 Agent 重发非幂等指令）。
    /// 返回 false 表示 Agent 不存在。
    pub async fn clear_pending_upgrade(&self, id: i64) -> Result<bool, StoreError> {
        let result =
            sqlx::query("UPDATE agents SET pending_upgrade = NULL, updated_at = ? WHERE id = ?")
                .bind(now_ms())
                .bind(id)
                .execute(&self.pool)
                .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 待补发升级指令视图（全库）：`pending_upgrade` 已记但未收 `UpgradeStatus`
    /// 回执（`upgrade_phase` 仍空）的 Agent——重连/启动补发输入面。返回
    /// (agent_id, 指令) 列表（按 id 排序输出稳定）。
    pub async fn pending_upgrade_resend(&self) -> Result<Vec<(i64, PendingUpgrade)>, StoreError> {
        let rows = sqlx::query_as::<_, (i64, String)>(
            "SELECT id, pending_upgrade FROM agents
             WHERE pending_upgrade IS NOT NULL AND upgrade_phase IS NULL
             ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(id, json)| {
                serde_json::from_str::<PendingUpgrade>(&json)
                    .map(|cmd| (id, cmd))
                    .map_err(StoreError::DefinitionJson)
            })
            .collect()
    }

    /// 某 Agent 的待补发升级指令（重连补发按 Agent 取用）。Agent 不存在或
    /// 无待补发均返回 `None`。
    pub async fn pending_upgrade_for(&self, id: i64) -> Result<Option<PendingUpgrade>, StoreError> {
        match self.get(id).await? {
            None => Ok(None),
            Some(row) => row.pending_upgrade(),
        }
    }
}

/// agents 行元组（列形态唯一收敛点，免逐查询散落 `Row::get`）。struct 而非
/// 元组：加列后共 19 列，超 sqlx 的 16 列元组上限（与 jobs `JobRowTuple` 同
/// 纪律）；`#[derive(sqlx::FromRow)]` 按列名映射，SELECT 列序无须与字段序
/// 对齐，但须含全部列。
#[derive(sqlx::FromRow)]
struct AgentRowTuple {
    id: i64,
    name: String,
    token_hash: String,
    system_labels: String,
    custom_labels: String,
    max_concurrency: i32,
    online: bool,
    disabled: bool,
    last_seen_at: Option<i64>,
    disk_usage: Option<String>,
    register_code_hash: String,
    register_code_used: bool,
    register_code_expires_at: Option<i64>,
    agent_version: Option<String>,
    upgrade_phase: Option<String>,
    upgrade_error: Option<String>,
    pending_upgrade: Option<String>,
    created_at: i64,
    updated_at: i64,
}

fn agent_row_from_tuple(row: AgentRowTuple) -> Result<AgentRow, StoreError> {
    Ok(AgentRow {
        id: row.id,
        name: row.name,
        token_hash: row.token_hash,
        system_labels: row.system_labels,
        custom_labels: row.custom_labels,
        max_concurrency: row.max_concurrency,
        online: row.online,
        disabled: row.disabled,
        last_seen_at: row.last_seen_at,
        disk_usage: row.disk_usage,
        register_code_hash: row.register_code_hash,
        register_code_used: row.register_code_used,
        register_code_expires_at: row.register_code_expires_at,
        agent_version: row.agent_version,
        upgrade_phase: row.upgrade_phase,
        upgrade_error: row.upgrade_error,
        pending_upgrade: row.pending_upgrade,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

#[cfg(test)]
#[path = "sqlite_tests.rs"]
mod behavior_tests;
