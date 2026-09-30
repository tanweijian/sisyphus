//! PostgreSQL aggregation adapter; SQL and row mapping stay in business persistence.

use super::*;
use crate::PostgresStore;

impl PostgresStore {
    /// Compute current values using the same queue, Agent and calendar semantics as SQLite.
    pub async fn snapshot(&self) -> Result<Snapshot, StoreError> {
        let rows = self.agents().list_agents().await?;
        let agents = AgentStats::from_rows(&rows, &self.agents().server_version())?;
        let details: Vec<Option<String>> =
            sqlx::query_scalar("SELECT waiting_detail FROM jobs WHERE status = 'queued'")
                .fetch_all(self.pool())
                .await?;
        let mut queue = BTreeMap::new();
        for detail in details {
            *queue.entry(classify(detail.as_deref())).or_insert(0) += 1_u64;
        }
        let slots_used: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM jobs WHERE status IN ('running', 'unknown')")
                .fetch_one(self.pool())
                .await?;
        let terminal: Vec<(String, i64)> = sqlx::query_as("SELECT status, COUNT(*) FROM builds WHERE status IN ('succeeded', 'failed', 'cancelled', 'timeout') GROUP BY status").fetch_all(self.pool()).await?;
        let (start, end) = local_day_bounds();
        let today: Vec<(String, i64)> = sqlx::query_as("SELECT status, COUNT(*) FROM builds WHERE status IN ('succeeded', 'failed', 'cancelled', 'timeout') AND finished_at >= $1 AND finished_at < $2 GROUP BY status").bind(start).bind(end).fetch_all(self.pool()).await?;
        // PostgreSQL SUM(bigint) is numeric; explicitly retain the bigint contract.
        let artifact_bytes: i64 =
            sqlx::query_scalar("SELECT COALESCE(SUM(size), 0)::bigint FROM artifacts")
                .fetch_one(self.pool())
                .await?;
        let log_bytes: i64 =
            sqlx::query_scalar("SELECT COALESCE(SUM(octet_length(data)), 0)::bigint FROM logs")
                .fetch_one(self.pool())
                .await?;
        let has_no_match = queue.iter().any(|(reason, depth)| {
            *depth > 0 && matches!(*reason, "no_online_agent" | "missing_labels")
        });
        Ok(Snapshot {
            queue,
            slots_used: slots_used as u64,
            agents_online: agents.online,
            agents_total: agents.total,
            slots_total: agents.slots_total,
            builds_terminal: terminal.into_iter().map(|(s, n)| (s, n as u64)).collect(),
            builds_today: today.into_iter().map(|(s, n)| (s, n as u64)).collect(),
            artifact_bytes: artifact_bytes.max(0) as u64,
            log_bytes: log_bytes.max(0) as u64,
            has_no_match,
            has_offline_agent: agents.has_offline,
            has_draining_incompatible: agents.has_draining_incompatible,
        })
    }
    /// Recent activity is ordered and filtered identically to the SQLite adapter.
    pub async fn recent_builds(
        &self,
        visible: &[Project],
        limit: usize,
    ) -> Result<Vec<RecentBuild>, StoreError> {
        let mut builds = Vec::new();
        for project in visible {
            let mut rows = self
                .execution()
                .list_builds(project.id, None, None, i64::MAX, 0)
                .await?;
            // Match SQLite list_by_project's seed order: stable activity sorting
            // retains descending build numbers when timestamps are equal.
            rows.sort_by_key(|row| std::cmp::Reverse(row.number));
            builds.extend(rows.into_iter().map(|row| (project, row)));
        }
        builds.sort_by_key(|(_, row)| std::cmp::Reverse(recency_key(row)));
        Ok(builds
            .into_iter()
            .take(limit)
            .map(|(project, row)| RecentBuild::from_row(&project.name, &row))
            .collect())
    }
}
