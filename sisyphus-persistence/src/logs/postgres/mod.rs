//! PostgreSQL log chunk storage. Archive bodies remain in the configured file store.

use sqlx::PgPool;
use std::sync::Arc;

#[path = "log_archives.rs"]
pub mod log_archives;

use crate::logs::{self, LogChunk, LogLocation, LogStore};
use sisyphus_storage::database::{StoreError, now_ms};
use sisyphus_storage::postgres::PgStore;
use std::path::Path;

/// Construct PostgreSQL log repositories on the installation's connection pool.
pub trait PostgresLogs {
    /// Live and legacy compressed chunks.
    fn log_chunks(&self) -> ChunkRepository;
    /// Terminal archive metadata and bodies.
    fn log_archives(&self, data_dir: &Path) -> log_archives::LocalLogArchiveStore;
}

impl PostgresLogs for PgStore {
    fn log_chunks(&self) -> ChunkRepository {
        ChunkRepository::new(self.pool_for_maintenance().clone())
    }

    fn log_archives(&self, data_dir: &Path) -> log_archives::LocalLogArchiveStore {
        log_archives::LocalLogArchiveStore::new(
            self.pool_for_maintenance().clone(),
            data_dir.join("log-archives"),
        )
    }
}

/// PostgreSQL log chunks, optionally reading published archives.
#[derive(Debug, Clone)]
pub struct ChunkRepository {
    pool: PgPool,
    archive: Option<Arc<log_archives::LocalLogArchiveStore>>,
}

impl ChunkRepository {
    /// Construct a log chunk repository from the migrated pool.
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            archive: None,
        }
    }

    /// Use terminal archives as the source of truth once they are published.
    pub fn with_archive(mut self, archive: log_archives::LocalLogArchiveStore) -> Self {
        self.archive = Some(Arc::new(archive));
        self
    }
}

impl LogStore for ChunkRepository {
    async fn append(&self, loc: LogLocation, chunks: Vec<LogChunk>) -> Result<(), StoreError> {
        if chunks.is_empty() {
            return Ok(());
        }
        let _guard = sisyphus_storage::postgres::lock_object_scope(loc.build_id).await;
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT id FROM builds WHERE id=$1 FOR NO KEY UPDATE")
            .bind(loc.build_id)
            .fetch_one(&mut *tx)
            .await?;
        let lost: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM log_archives WHERE job_id=$1 AND attempt=$2 AND state='lost')")
            .bind(loc.job_id).bind(loc.attempt).fetch_one(&mut *tx).await?;
        if lost {
            return Ok(());
        }
        for chunk in chunks {
            let events = match logs::decode_chunk(&chunk) {
                Ok(events) => events,
                Err(error) => {
                    tracing::warn!(job_id=loc.job_id, attempt=loc.attempt, %error, "损坏的日志 chunk 已跳过");
                    continue;
                }
            };
            let meta = logs::chunk_meta(&events);
            let start_seq = i64::try_from(chunk.start_seq)
                .map_err(|_| StoreError::Invalid("日志序号超出范围".into()))?;
            let end_seq = i64::try_from(meta.end_seq)
                .map_err(|_| StoreError::Invalid("日志序号超出范围".into()))?;
            sqlx::query("INSERT INTO logs (build_id,job_id,attempt,start_seq,end_seq,step,stream,data,created_at)
                VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT (job_id,attempt,start_seq) DO NOTHING")
                .bind(loc.build_id).bind(loc.job_id).bind(loc.attempt).bind(start_seq).bind(end_seq)
                .bind(meta.step).bind(meta.stream).bind(&chunk.compressed).bind(now_ms())
                .execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn read_from(
        &self,
        loc: LogLocation,
        from_seq: u64,
    ) -> Result<Vec<LogChunk>, StoreError> {
        if let Some(archive) = &self.archive
            && let Some(values) = archive
                .read_events(loc.job_id, loc.attempt, from_seq)
                .await?
        {
            let events = values
                .into_iter()
                .filter_map(log_archives::agent_json_event)
                .collect::<Vec<_>>();
            return Ok(if events.is_empty() {
                Vec::new()
            } else {
                vec![logs::encode_chunk(&events)]
            });
        }
        let from_seq =
            i64::try_from(from_seq).map_err(|_| StoreError::Invalid("日志序号超出范围".into()))?;
        let rows: Vec<(i64, Vec<u8>)> = sqlx::query_as(
            "SELECT start_seq,data FROM logs
            WHERE build_id=$1 AND job_id=$2 AND attempt=$3 AND (start_seq >= $4 OR end_seq >= $4)
            ORDER BY start_seq",
        )
        .bind(loc.build_id)
        .bind(loc.job_id)
        .bind(loc.attempt)
        .bind(from_seq)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(start_seq, compressed)| LogChunk {
                start_seq: start_seq as u64,
                compressed,
            })
            .collect())
    }
}
