//! Log archive loss confirmation and its audit event share one business transaction.

use sisyphus_storage::database::{StoreError, now_ms};
use sqlx::{PgPool, SqlitePool};

/// Mark a terminal SQLite job's pending archive lost and append its audit event atomically.
pub async fn sqlite_mark_lost(
    pool: &SqlitePool,
    job: i64,
    attempt: i32,
    reason: &str,
    actor: &str,
) -> Result<(), StoreError> {
    let mut tx = pool.begin().await?;
    let now = now_ms();
    let changed = sqlx::query("UPDATE log_archives SET state='lost', lost_reason=?, lost_at=?
        WHERE job_id=? AND attempt=? AND state='pending'
        AND EXISTS (SELECT 1 FROM jobs WHERE id=job_id AND status NOT IN ('queued', 'running', 'unknown'))")
        .bind(reason).bind(now).bind(job).bind(attempt).execute(&mut *tx).await?;
    if changed.rows_affected() != 1 {
        return Err(StoreError::Conflict(
            "只有待归档日志可以标记永久丢失".into(),
        ));
    }
    let detail = serde_json::json!({"job_id":job,"attempt":attempt,"reason":reason}).to_string();
    sqlx::query("INSERT INTO audit_log (ts, actor, event_type, project_name, detail) VALUES (?, ?, 'log_archive_lost', NULL, ?)")
        .bind(now).bind(actor).bind(detail).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// Mark a terminal PostgreSQL job's pending archive lost and append its audit event atomically.
pub async fn postgres_mark_lost(
    pool: &PgPool,
    job: i64,
    attempt: i32,
    reason: &str,
    actor: &str,
) -> Result<(), StoreError> {
    let mut tx = pool.begin().await?;
    let now = now_ms();
    let changed = sqlx::query("UPDATE log_archives SET state='lost', lost_reason=$1, lost_at=$2
        WHERE job_id=$3 AND attempt=$4 AND state='pending'
        AND EXISTS (SELECT 1 FROM jobs WHERE id=job_id AND status NOT IN ('queued', 'running', 'unknown'))")
        .bind(reason).bind(now).bind(job).bind(attempt).execute(&mut *tx).await?;
    if changed.rows_affected() != 1 {
        return Err(StoreError::Conflict(
            "只有待归档日志可以标记永久丢失".into(),
        ));
    }
    let detail = serde_json::json!({"job_id":job,"attempt":attempt,"reason":reason}).to_string();
    sqlx::query("INSERT INTO audit_log (ts, actor, event_type, project_name, detail) VALUES ($1, $2, 'log_archive_lost', NULL, $3)")
        .bind(now).bind(actor).bind(detail).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}
