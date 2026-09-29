//! PostgreSQL Agent registration, heartbeat, dispatch eligibility, and upgrade metadata.

use sisyphus_storage::{
    agents::{
        registry::{AgentRow, AgentVersion, NewAgent, PendingUpgrade},
        upgrade_packages::UpgradePackageMeta,
    },
    database::{StoreError, now_ms},
    logs::agent_log_buffers::LogBufferReport,
    postgres::PgStore,
};
use sqlx::{PgPool, Row, postgres::PgRow};

/// PostgreSQL Agent and upgrade metadata repository.
#[derive(Debug, Clone)]
pub struct AgentRepo {
    pool: PgPool,
}
const AGENT_COLUMNS: &str = "id, name, token_hash, system_labels, custom_labels, max_concurrency, online, disabled, last_seen_at, disk_usage, register_code_hash, register_code_used, register_code_expires_at, agent_version, upgrade_phase, upgrade_error, pending_upgrade, created_at, updated_at";

fn agent(row: PgRow) -> Result<AgentRow, StoreError> {
    Ok(AgentRow {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        token_hash: row.try_get("token_hash")?,
        system_labels: row.try_get("system_labels")?,
        custom_labels: row.try_get("custom_labels")?,
        max_concurrency: row.try_get("max_concurrency")?,
        online: row.try_get("online")?,
        disabled: row.try_get("disabled")?,
        last_seen_at: row.try_get("last_seen_at")?,
        disk_usage: row.try_get("disk_usage")?,
        register_code_hash: row.try_get("register_code_hash")?,
        register_code_used: row.try_get("register_code_used")?,
        register_code_expires_at: row.try_get("register_code_expires_at")?,
        agent_version: row.try_get("agent_version")?,
        upgrade_phase: row.try_get("upgrade_phase")?,
        upgrade_error: row.try_get("upgrade_error")?,
        pending_upgrade: row.try_get("pending_upgrade")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn unique(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(|e| e.code().as_deref() == Some("23505"))
}

#[allow(missing_docs)]
impl AgentRepo {
    /// Assemble from the transitional PostgreSQL store without exposing the pool to Server.
    pub fn from_store(store: &PgStore) -> Self {
        Self::new(store.pool_for_maintenance().clone())
    }

    /// Count active jobs assigned to this Agent while job SQL remains in the execution store.
    pub async fn active_jobs_by_agent(&self, id: i64) -> Result<i64, StoreError> {
        sisyphus_storage::postgres::execution::ExecutionStore::new(self.pool.clone())
            .active_jobs_by_agent(id)
            .await
    }

    /// Reserve an Agent slot and move a queued job to running in one transaction.
    pub async fn dispatch_job(&self, id: i64, agent_id: i64, at: i64) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await?;
        let running: Option<bool> = sqlx::query_scalar("SELECT b.status = 'running' FROM builds b JOIN jobs j ON j.build_id = b.id WHERE j.id = $1 FOR UPDATE OF b")
            .bind(id).fetch_optional(&mut *tx).await?;
        if running != Some(true) {
            return Ok(false);
        }
        let agent: Option<(bool, bool, i32)> = sqlx::query_as(
            "SELECT online,disabled,max_concurrency FROM agents WHERE id = $1 FOR UPDATE",
        )
        .bind(agent_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((true, false, capacity)) = agent else {
            return Ok(false);
        };
        let occupied: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM jobs WHERE agent_id = $1 AND status IN ('running','unknown')",
        )
        .bind(agent_id)
        .fetch_one(&mut *tx)
        .await?;
        if occupied >= i64::from(capacity) {
            return Ok(false);
        }
        let result = sqlx::query("UPDATE jobs SET status = 'running', agent_id = $1, started_at = COALESCE(started_at,$2), finished_at = NULL, unknown_at = NULL, waiting_detail = NULL WHERE id = $3 AND status = 'queued'")
            .bind(agent_id).bind(at).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(result.rows_affected() > 0)
    }

    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub fn server_version(&self) -> AgentVersion {
        AgentVersion::server()
    }

    pub async fn create_agent(&self, input: NewAgent) -> Result<AgentRow, StoreError> {
        let now = now_ms();
        let row = sqlx::query(sqlx::AssertSqlSafe(format!("INSERT INTO agents (name, token_hash, system_labels, custom_labels, max_concurrency, register_code_hash, register_code_expires_at, created_at, updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$8) RETURNING {AGENT_COLUMNS}")))
            .bind(&input.name).bind(&input.token_hash).bind(&input.system_labels)
            .bind(&input.custom_labels).bind(input.max_concurrency)
            .bind(&input.register_code_hash).bind(input.register_code_expires_at)
            .bind(now).fetch_one(&self.pool).await;
        match row {
            Ok(row) => agent(row),
            Err(error) if unique(&error) => Err(StoreError::Unique(format!(
                "Agent 名已存在：{}",
                input.name
            ))),
            Err(error) => Err(error.into()),
        }
    }

    pub async fn agent(&self, id: i64) -> Result<Option<AgentRow>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {AGENT_COLUMNS} FROM agents WHERE id = $1"
        )))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .map(agent)
        .transpose()
    }

    pub async fn agent_by_name(&self, name: &str) -> Result<Option<AgentRow>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {AGENT_COLUMNS} FROM agents WHERE name = $1"
        )))
        .bind(name)
        .fetch_optional(&self.pool)
        .await?
        .map(agent)
        .transpose()
    }

    pub async fn agent_by_token(&self, hash: &str) -> Result<Option<AgentRow>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {AGENT_COLUMNS} FROM agents WHERE token_hash = $1 AND NOT disabled"
        )))
        .bind(hash)
        .fetch_optional(&self.pool)
        .await?
        .map(agent)
        .transpose()
    }

    pub async fn agent_by_register_code(&self, hash: &str) -> Result<Option<AgentRow>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {AGENT_COLUMNS} FROM agents WHERE register_code_hash = $1"
        )))
        .bind(hash)
        .fetch_optional(&self.pool)
        .await?
        .map(agent)
        .transpose()
    }

    pub async fn list_agents(&self) -> Result<Vec<AgentRow>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {AGENT_COLUMNS} FROM agents ORDER BY name"
        )))
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(agent)
        .collect()
    }

    pub async fn online_agents(&self) -> Result<Vec<AgentRow>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {AGENT_COLUMNS} FROM agents WHERE online ORDER BY name"
        )))
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(agent)
        .collect()
    }

    pub async fn set_agent_disabled(&self, id: i64, disabled: bool) -> Result<bool, StoreError> {
        let result = sqlx::query("UPDATE agents SET disabled = $1, updated_at = $2 WHERE id = $3")
            .bind(disabled)
            .bind(now_ms())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn update_agent(
        &self,
        id: i64,
        max_concurrency: i32,
        custom_labels: &str,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query("UPDATE agents SET max_concurrency = $1, custom_labels = $2, updated_at = $3 WHERE id = $4")
            .bind(max_concurrency).bind(custom_labels).bind(now_ms()).bind(id).execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn redeem_register_code(
        &self,
        id: i64,
        new_hash: &str,
        now: i64,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query("UPDATE agents SET token_hash = $1, register_code_used = TRUE, updated_at = $2 WHERE id = $3 AND NOT register_code_used AND NOT disabled AND (register_code_expires_at IS NULL OR register_code_expires_at > $2)")
            .bind(new_hash).bind(now).bind(id).execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn mark_agent_online(
        &self,
        id: i64,
        labels: &str,
        concurrency: Option<i32>,
        at: i64,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query("UPDATE agents SET online = TRUE, system_labels = $1, last_seen_at = $2, max_concurrency = COALESCE($3, max_concurrency), updated_at = $4 WHERE id = $5 AND NOT disabled")
            .bind(labels).bind(at).bind(concurrency).bind(now_ms()).bind(id).execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn agent_heartbeat(
        &self,
        id: i64,
        labels: &str,
        disk_usage: Option<&str>,
        at: i64,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query("UPDATE agents SET online = TRUE, system_labels = $1, last_seen_at = $2, disk_usage = COALESCE($3, disk_usage), updated_at = $4 WHERE id = $5 AND NOT disabled")
            .bind(labels).bind(at).bind(disk_usage).bind(now_ms()).bind(id).execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn mark_agent_offline(&self, id: i64, at: i64) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE agents SET online = FALSE, last_seen_at = $1, updated_at = $2 WHERE id = $3",
        )
        .bind(at)
        .bind(now_ms())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn agent_has_slots(&self, id: i64) -> Result<bool, StoreError> {
        let has: bool = sqlx::query_scalar("SELECT a.online AND NOT a.disabled AND NOT COALESCE((SELECT pressured FROM agent_log_buffers WHERE agent_id = a.id), FALSE) AND (SELECT COUNT(*) FROM jobs j WHERE j.agent_id = a.id AND j.status IN ('running','unknown')) < a.max_concurrency FROM agents a WHERE a.id = $1")
            .bind(id).fetch_optional(&self.pool).await?.unwrap_or(false);
        Ok(has)
    }

    pub async fn report_agent_log_buffer(
        &self,
        id: i64,
        report: &LogBufferReport,
    ) -> Result<(), StoreError> {
        sqlx::query("INSERT INTO agent_log_buffers (agent_id,bytes,capacity_bytes,pending_archives,pressured,last_error,reported_at) VALUES ($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(agent_id) DO UPDATE SET bytes=EXCLUDED.bytes,capacity_bytes=EXCLUDED.capacity_bytes,pending_archives=EXCLUDED.pending_archives,pressured=EXCLUDED.pressured,last_error=EXCLUDED.last_error,reported_at=EXCLUDED.reported_at")
            .bind(id).bind(report.bytes).bind(report.capacity_bytes).bind(report.pending_archives)
            .bind(report.pressured).bind(&report.last_error).bind(report.reported_at)
            .execute(&self.pool).await?;
        Ok(())
    }

    pub async fn latest_agent_log_buffer(
        &self,
        id: i64,
    ) -> Result<Option<LogBufferReport>, StoreError> {
        Ok(sqlx::query_as("SELECT bytes,capacity_bytes,pending_archives,pressured,last_error,reported_at FROM agent_log_buffers WHERE agent_id = $1")
            .bind(id).fetch_optional(&self.pool).await?)
    }

    pub async fn match_agents(
        &self,
        preferred: Option<i64>,
        required: &[String],
    ) -> Result<Vec<i64>, StoreError> {
        let mut matched = Vec::new();
        for row in self.online_agents().await? {
            if !row.dispatchable(&self.server_version())? || !self.agent_has_slots(row.id).await? {
                continue;
            }
            let labels = row.all_labels()?;
            if required.iter().all(|tag| labels.contains(tag)) {
                matched.push(row.id);
            }
        }
        if let Some(id) = preferred
            && let Some(pos) = matched.iter().position(|candidate| *candidate == id)
        {
            matched.remove(pos);
            matched.insert(0, id);
        }
        Ok(matched)
    }

    pub async fn set_agent_version(
        &self,
        id: i64,
        version: &AgentVersion,
    ) -> Result<bool, StoreError> {
        let json = serde_json::to_string(version).map_err(StoreError::DefinitionJson)?;
        let result =
            sqlx::query("UPDATE agents SET agent_version = $1, updated_at = $2 WHERE id = $3")
                .bind(json)
                .bind(now_ms())
                .bind(id)
                .execute(&self.pool)
                .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn set_upgrade_status(
        &self,
        id: i64,
        phase: &str,
        error: Option<&str>,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query("UPDATE agents SET upgrade_phase = $1, upgrade_error = COALESCE($2, upgrade_error), updated_at = $3 WHERE id = $4")
            .bind(phase).bind(error).bind(now_ms()).bind(id).execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn clear_upgrade_state(&self, id: i64) -> Result<bool, StoreError> {
        let result = sqlx::query("UPDATE agents SET upgrade_phase = NULL, upgrade_error = NULL, updated_at = $1 WHERE id = $2")
            .bind(now_ms()).bind(id).execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn set_pending_upgrade(
        &self,
        id: i64,
        cmd: &PendingUpgrade,
    ) -> Result<bool, StoreError> {
        let json = serde_json::to_string(cmd).map_err(StoreError::DefinitionJson)?;
        let result =
            sqlx::query("UPDATE agents SET pending_upgrade = $1, updated_at = $2 WHERE id = $3")
                .bind(json)
                .bind(now_ms())
                .bind(id)
                .execute(&self.pool)
                .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn clear_pending_upgrade(&self, id: i64) -> Result<bool, StoreError> {
        let result =
            sqlx::query("UPDATE agents SET pending_upgrade = NULL, updated_at = $1 WHERE id = $2")
                .bind(now_ms())
                .bind(id)
                .execute(&self.pool)
                .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn pending_upgrades(&self) -> Result<Vec<(i64, PendingUpgrade)>, StoreError> {
        let rows: Vec<(i64, String)> = sqlx::query_as("SELECT id, pending_upgrade FROM agents WHERE pending_upgrade IS NOT NULL AND upgrade_phase IS NULL ORDER BY id")
            .fetch_all(&self.pool).await?;
        rows.into_iter()
            .map(|(id, json)| {
                serde_json::from_str(&json)
                    .map(|cmd| (id, cmd))
                    .map_err(StoreError::DefinitionJson)
            })
            .collect()
    }

    pub async fn pending_upgrade_for(&self, id: i64) -> Result<Option<PendingUpgrade>, StoreError> {
        self.agent(id)
            .await?
            .map(|row| row.pending_upgrade())
            .transpose()
            .map(Option::flatten)
    }

    pub async fn record_upgrade_package(
        &self,
        meta: &UpgradePackageMeta,
    ) -> Result<(), StoreError> {
        let version = serde_json::to_string(&meta.version).map_err(StoreError::DefinitionJson)?;
        sqlx::query("INSERT INTO upgrade_packages (package_name,version,target_os,target_arch,size,sha256,created_at) VALUES ($1,$2,$3,$4,$5,$6,$7) ON CONFLICT (package_name) DO UPDATE SET version=EXCLUDED.version,target_os=EXCLUDED.target_os,target_arch=EXCLUDED.target_arch,size=EXCLUDED.size,sha256=EXCLUDED.sha256,created_at=EXCLUDED.created_at")
            .bind(&meta.package_name).bind(version).bind(meta.target_os.as_str()).bind(meta.target_arch.as_str())
            .bind(meta.size as i64).bind(&meta.sha256).bind(meta.created_at).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn upgrade_package(
        &self,
        name: &str,
    ) -> Result<Option<UpgradePackageMeta>, StoreError> {
        sqlx::query("SELECT package_name,version,target_os,target_arch,size,sha256,created_at FROM upgrade_packages WHERE package_name = $1")
            .bind(name).fetch_optional(&self.pool).await?.map(upgrade_package).transpose()
    }

    pub async fn upgrade_packages(&self) -> Result<Vec<UpgradePackageMeta>, StoreError> {
        sqlx::query("SELECT package_name,version,target_os,target_arch,size,sha256,created_at FROM upgrade_packages ORDER BY package_name")
            .fetch_all(&self.pool).await?.into_iter().map(upgrade_package).collect()
    }

    pub async fn delete_upgrade_package(&self, name: &str) -> Result<bool, StoreError> {
        Ok(
            sqlx::query("DELETE FROM upgrade_packages WHERE package_name = $1")
                .bind(name)
                .execute(&self.pool)
                .await?
                .rows_affected()
                > 0,
        )
    }
}

fn upgrade_package(row: PgRow) -> Result<UpgradePackageMeta, StoreError> {
    use sisyphus_storage::agents::upgrade_packages::{TargetArch, TargetOs};
    let version_json: String = row.try_get("version")?;
    Ok(UpgradePackageMeta {
        package_name: row.try_get("package_name")?,
        version: serde_json::from_str(&version_json).map_err(StoreError::DefinitionJson)?,
        target_os: TargetOs::parse(&row.try_get::<String, _>("target_os")?)?,
        target_arch: TargetArch::parse(&row.try_get::<String, _>("target_arch")?)?,
        size: row.try_get::<i64, _>("size")? as u64,
        sha256: row.try_get("sha256")?,
        created_at: row.try_get("created_at")?,
    })
}
