//! 审计日志 repo（票 B2b-T7，ADR-0015）：安全事件的记账与回放。
//!
//! **只增契约**：本 repo 只提供 [`AuditRepo::insert`]（记账）与
//! [`AuditRepo::query`]（回放）两个方法——没有任何 UPDATE/DELETE 途径，
//! 这就是防改写契约的兑现面（v1 不做防篡改哈希链，ADR-0015：单机 SQLite
//! 无独立可信存储，能改审计表的人也能重算链）。新消费面只能新增事件来源
//! （调 `insert`），不能改历史。
//!
//! 事件类型取值域由 [`AuditEvent`] 单点收敛（本票 B2b 面清单；Agent 批次、
//! 项目删、全局配置变更等来源随各自批次补进枚举）。`actor` 为操作人实名
//! （认证用户名）；`project_name` 可空（项目域事件记项目**名**不记引用——
//! 项目行可能随未来批次删除，审计回放不悬空）；`detail` 为 JSON 文本
//! （机密事件只记名+操作人+时间，永不记值——值形态在本模块不存在）。

use sqlx::{SqliteConnection, SqlitePool};

use super::StoreError;

pub use sisyphus_storage::security::audit::{AuditEntry, AuditEvent, AuditQuery};

/// 审计 repo：只增（[`Self::insert`]）+ 回放（[`Self::query`]）。
#[derive(Debug, Clone)]
pub struct AuditRepo {
    pool: SqlitePool,
}

impl AuditRepo {
    /// 以连接池构造。
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 记一笔审计（唯一写入途径）：时间由调用侧传入（与业务写入同一取值，
    /// 假时钟可驱动过滤测试）。返回落定后的行（id 可回读）。
    pub async fn insert(
        &self,
        ts: i64,
        actor: &str,
        event: AuditEvent,
        project_name: Option<&str>,
        detail: Option<&str>,
    ) -> Result<AuditEntry, StoreError> {
        let mut conn = self.pool.acquire().await?;
        Self::insert_on(&mut conn, ts, actor, event, project_name, detail).await
    }

    /// Write an audit event using the caller's connection or transaction.
    pub(crate) async fn insert_on(
        conn: &mut SqliteConnection,
        ts: i64,
        actor: &str,
        event: AuditEvent,
        project_name: Option<&str>,
        detail: Option<&str>,
    ) -> Result<AuditEntry, StoreError> {
        let result = sqlx::query(
            "INSERT INTO audit_log (ts, actor, event_type, project_name, detail)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(ts)
        .bind(actor)
        .bind(event.as_str())
        .bind(project_name)
        .bind(detail)
        .execute(conn)
        .await?;
        Ok(AuditEntry {
            id: result.last_insert_rowid(),
            ts,
            actor: actor.to_string(),
            event: event.as_str().to_string(),
            project_name: project_name.map(ToOwned::to_owned),
            detail: detail.map(ToOwned::to_owned),
        })
    }

    /// 回放：按条件过滤（AND 组合，全部可选）+ 分页，时间倒序（新事件在
    /// 前；同毫秒按 id 倒序——审计页「最新在前」的稳定排序）。
    ///
    /// 空过滤以 SQL 侧 `? IS NULL OR …` 哨兵短路：固定形态查询、逐条件
    /// 值绑定两次（同值），免动态拼 SQL 的类型体操——缺省条件以 NULL 绑定
    /// 即整条件跳过。
    pub async fn query(
        &self,
        filter: &AuditQuery,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<AuditEntry>, StoreError> {
        let rows = sqlx::query_as::<_, (i64, i64, String, String, Option<String>, Option<String>)>(
            "SELECT id, ts, actor, event_type, project_name, detail FROM audit_log
             WHERE (? IS NULL OR ts >= ?)
               AND (? IS NULL OR ts <= ?)
               AND (? IS NULL OR actor = ?)
               AND (? IS NULL OR project_name = ?)
               AND (? IS NULL OR event_type = ?)
             ORDER BY ts DESC, id DESC LIMIT ? OFFSET ?",
        )
        .bind(filter.since)
        .bind(filter.since)
        .bind(filter.until)
        .bind(filter.until)
        .bind(filter.user.as_deref())
        .bind(filter.user.as_deref())
        .bind(filter.project.as_deref())
        .bind(filter.project.as_deref())
        .bind(filter.event.as_deref())
        .bind(filter.event.as_deref())
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, ts, actor, event, project_name, detail)| AuditEntry {
                id,
                ts,
                actor,
                event,
                project_name,
                detail,
            })
            .collect())
    }
}
