//! 保留策略清理（票 #78/#121/#132，ADR-0013/0026/0027）：日志与本地产物共享
//! per-build 保留期（Server 全局配置，默认 30 天），每日低频扫描清理过期
//! 构建的日志与本地产物；构建记录及其它后端产物永久保留。
//! 新日志归档按 attempt 执行结束时间和独立 log_retention_days 清理，保留墓碑。
//!
//! - [`sweep`]：每日扫描。**旧 per-build 保留语义**——一次构建的旧日志与本地产物是
//!   一个整体（重跑 attempt+1 会追加新日志、同名再传刷新产物，同构建数据
//!   落在同一保留期），故过期判定取该构建「最新活动时刻」= max(最近日志
//!   落库时刻, 最近产物上传时刻)，早于 cutoff（now - retention_days）即整
//!   构建过期，日志 chunk 与本地产物一起删。只删数据，builds/jobs 和其它
//!   后端记录保留。
//! - [`delete_build_data`]：手动删构建复用同一裁剪（`purge_build`）——
//!   立即删除该构建的日志与本地产物、回收空目录；其它后端留给自己的删除
//!   流程。
//! - 产物字节层容错：元数据与磁盘文件竞争（上传半截/磁盘丢失）时缺失文件
//!   记日志跳过、目录非空不回收——不炸扫描、不误删他人数据。
//! - 与迁移备份协同：清理只删 `artifacts/<build_id>/` 目录内字节，绝不触碰
//!   `backups/`（ADR-0010 迁移前备份目录，与产物布局同级的兄弟目录）。

use std::path::Path;

use crate::execution::BuildStatus;
use crate::object_store::S3Client;
use sqlx::PgPool;

use crate::database::StoreError;

/// 每日清理扫描的周期（ADR-0013「每日低频扫描」；启动先跑一轮，之后 24h
/// 一轮，MissedTickBehavior::Skip——错过不补跑）。
pub const CLEANUP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// 后台每日清理任务（main.rs 与 trigger/心跳扫描同生命周期 spawn，单实例
/// 纪律）：启动先跑一轮（初次部署即清一次遗留），之后按 [`CLEANUP_INTERVAL`]
/// 周期跑 [`sweep`]。运行期不返回（进程级生命周期），错误记日志续跑。
pub async fn run_daily_cleanup(
    pool: PgPool,
    artifacts_root: std::path::PathBuf,
    retention_days: i64,
) {
    run_daily_cleanup_with_s3(pool, artifacts_root, retention_days, None).await;
}

/// 生产清理器额外接受可选 S3；运行期故障只留积压，下一轮重试。
pub async fn run_daily_cleanup_with_s3(
    pool: PgPool,
    artifacts_root: std::path::PathBuf,
    retention_days: i64,
    s3: Option<std::sync::Arc<S3Client>>,
) {
    run_daily_cleanup_with_log_retention(pool, artifacts_root, retention_days, 30, s3).await;
}

/// 新日志归档使用独立的保留配置；日志 chunk 沿用原规则。
pub async fn run_daily_cleanup_with_log_retention(
    pool: PgPool,
    artifacts_root: std::path::PathBuf,
    retention_days: i64,
    log_retention_days: i64,
    s3: Option<std::sync::Arc<S3Client>>,
) {
    let mut ticker = tokio::time::interval(CLEANUP_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        // 首 tick 立即触发（interval 首 tick 即 now），等价「启动先跑一轮」。
        ticker.tick().await;
        match sweep_with_log_retention(
            &pool,
            &artifacts_root,
            crate::database::now_ms(),
            retention_days,
            log_retention_days,
            s3.as_deref(),
        )
        .await
        {
            Ok(report) if report.builds_purged > 0 => tracing::info!(
                builds = report.builds_purged,
                logs = report.logs_deleted,
                artifact_files = report.artifact_files_deleted,
                artifact_meta = report.artifact_meta_deleted,
                dirs = report.empty_dirs_reclaimed,
                "保留清理：已清理过期构建数据"
            ),
            Ok(_) => tracing::trace!("保留清理：无过期构建"),
            Err(e) => tracing::warn!(error = %e, "保留清理扫描失败（下轮重试）"),
        }
    }
}

/// 单轮清理报告（测试断言 + 日志计数）。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CleanupReport {
    /// 过期被清理的构建数（sweep 的构建粒度）。
    pub builds_purged: usize,
    /// 删除的日志 chunk 行数。
    pub logs_deleted: i64,
    /// 删除的产物字节文件数（磁盘）。
    pub artifact_files_deleted: usize,
    /// 删除的产物元数据行数。
    pub artifact_meta_deleted: i64,
    /// 回收的空构建目录数（`artifacts/<build_id>/`）。
    pub empty_dirs_reclaimed: usize,
    /// 删除的终态日志归档行数。
    pub log_archives_deleted: i64,
    /// 删除的归档正文/索引文件数。
    pub log_archive_files_deleted: usize,
}

/// 每日扫描：找出「最新活动早于 cutoff」的过期构建，逐个 `purge_build`。
/// `now` 注入（生产 [`crate::database::now_ms`]，测试假时钟）；`retention_days` 来自合并后
/// 配置（默认 30）。单个构建裁剪失败记日志不中断全扫（运维面容错）。
pub async fn sweep(
    pool: &PgPool,
    artifacts_root: &Path,
    now: i64,
    retention_days: i64,
) -> Result<CleanupReport, StoreError> {
    sweep_with_s3(pool, artifacts_root, now, retention_days, None).await
}

/// 同 [`sweep`]，并清理 S3 归档及中断后遗留的候选对象。
pub async fn sweep_with_s3(
    pool: &PgPool,
    artifacts_root: &Path,
    now: i64,
    retention_days: i64,
    s3: Option<&S3Client>,
) -> Result<CleanupReport, StoreError> {
    sweep_with_log_retention(pool, artifacts_root, now, retention_days, 30, s3).await
}

/// 一轮独立保留期扫描（假时钟为测试缝）。
pub async fn sweep_with_log_retention(
    pool: &PgPool,
    artifacts_root: &Path,
    now: i64,
    retention_days: i64,
    log_retention_days: i64,
    s3: Option<&S3Client>,
) -> Result<CleanupReport, StoreError> {
    let cutoff = now - retention_days.max(1) * 24 * 60 * 60 * 1000;
    let log_cutoff = now.saturating_sub(
        log_retention_days
            .max(1)
            .saturating_mul(24 * 60 * 60 * 1000),
    );
    let mut report = purge_expired_archives(pool, log_cutoff, s3).await?;
    let build_ids = sqlx::query_scalar::<_, i64>(
        "SELECT activity.build_id FROM (
             SELECT build_id, created_at AS last FROM logs
             UNION ALL
             SELECT build_id, created_at AS last FROM artifacts WHERE backend = 'local'
         ) activity JOIN builds b ON b.id=activity.build_id
         WHERE b.status IN ('succeeded', 'failed', 'cancelled', 'timeout')
         GROUP BY activity.build_id HAVING MAX(activity.last) < $1",
    )
    .bind(cutoff)
    .fetch_all(pool)
    .await?;

    for build_id in build_ids {
        match purge_build(pool, artifacts_root, build_id, s3, false, Some(cutoff)).await {
            Ok(partial) => {
                if partial == CleanupReport::default() {
                    continue;
                }
                report.builds_purged += 1;
                report.logs_deleted += partial.logs_deleted;
                report.artifact_files_deleted += partial.artifact_files_deleted;
                report.artifact_meta_deleted += partial.artifact_meta_deleted;
                report.empty_dirs_reclaimed += partial.empty_dirs_reclaimed;
                report.log_archives_deleted += partial.log_archives_deleted;
                report.log_archive_files_deleted += partial.log_archive_files_deleted;
            }
            Err(e) => tracing::warn!(build_id, error = %e, "保留清理：构建数据裁剪失败"),
        }
    }
    // 归档行可能已删，但迟到的 CopyObject 仍可在首次 DELETE 后生成对象。
    // 保留候选 key 登记，后续每日扫描继续幂等删除（S3 不可用则下次重试）。
    if let Some(s3) = s3 {
        let orphan_keys = sqlx::query_scalar::<_, String>(
            "SELECT c.key FROM log_archive_publish_candidates c
             WHERE NOT EXISTS (SELECT 1 FROM log_archives a WHERE a.job_id=c.job_id AND a.attempt=c.attempt)",
        )
        .fetch_all(pool)
        .await?;
        for key in orphan_keys {
            if let Err(error) = s3.delete_object(&key).await {
                tracing::warn!(key, error = %error, "迟到的日志归档候选对象清理失败，保留登记待重试");
            }
        }
    }
    Ok(report)
}

/// 按 attempt 终态归档时间独立清理归档；查看、重试或同构建的新活动不会
/// 延长旧 attempt 的日志保留期。`created_at` 在终态 pending 首次登记时写入。
async fn purge_expired_archives(
    pool: &PgPool,
    cutoff: i64,
    s3: Option<&S3Client>,
) -> Result<CleanupReport, StoreError> {
    let rows = sqlx::query_as::<_, (i64, i32, String)>(
        "SELECT a.job_id, a.attempt, a.state FROM log_archives a
         JOIN jobs j ON j.id=a.job_id
         WHERE a.state='lost' OR (COALESCE(a.execution_finished_at, a.created_at) <= $1
             AND (a.execution_finished_at IS NOT NULL
                  OR j.status NOT IN ('queued', 'running', 'unknown')))",
    )
    .bind(cutoff)
    .fetch_all(pool)
    .await?;
    let mut report = CleanupReport::default();
    for (job_id, attempt, state) in &rows {
        // UPDATE 会等待并发发布的行锁；RETURNING 取锁定后的实际正文位置。
        let Some((path, index_path, backend, temp_path)) =
            sqlx::query_as::<_, (String, String, String, Option<String>)>(
                "UPDATE log_archives SET state='lost',
                lost_reason=COALESCE(lost_reason, 'retention_expired'),
                lost_at=COALESCE(lost_at, $1)
             WHERE job_id=$2 AND attempt=$3
                 AND (state='lost' OR (COALESCE(execution_finished_at, created_at) <= $4
                 AND (execution_finished_at IS NOT NULL OR EXISTS (SELECT 1 FROM jobs WHERE id=$2
                   AND status NOT IN ('queued', 'running', 'unknown')))))
             RETURNING path, index_path, backend, temp_path",
            )
            .bind(super::now_ms())
            .bind(job_id)
            .bind(attempt)
            .bind(cutoff)
            .fetch_optional(pool)
            .await?
        else {
            continue;
        };
        let candidates = archive_candidates(pool, *job_id, *attempt).await?;
        if !delete_archive_bytes(
            &candidates,
            ArchiveBytes {
                backend: &backend,
                path: &path,
                index_path: &index_path,
                temp_path: temp_path.as_deref(),
            },
            s3,
            &mut report,
        )
        .await?
        {
            continue;
        }
        tracing::debug!(job_id, attempt, "已按 attempt 保留期删除日志归档");
        sqlx::query(
            "UPDATE log_archives SET index_json=NULL WHERE job_id=$1 AND attempt=$2 AND state='lost'",
        )
        .bind(job_id)
        .bind(attempt)
        .execute(pool)
        .await?;
        if state != "lost" {
            report.log_archives_deleted += 1;
        }
    }
    Ok(report)
}

struct ArchiveBytes<'a> {
    backend: &'a str,
    path: &'a str,
    index_path: &'a str,
    temp_path: Option<&'a str>,
}

/// 已撤销的日志正文立即尝试删除；失败保留登记，日常扫描会重试。
pub async fn cleanup_lost_archives(pool: &PgPool, s3: Option<&S3Client>) -> Result<(), StoreError> {
    purge_expired_archives(pool, i64::MIN, s3).await?;
    Ok(())
}

async fn delete_archive_bytes(
    candidates: &[String],
    archive: ArchiveBytes<'_>,
    s3: Option<&S3Client>,
    report: &mut CleanupReport,
) -> Result<bool, StoreError> {
    // 候选对象属于发布尝试，不属于行当前的后端：pending S3 改走 local
    // 后也须先回收它们，不能因行级联删除而丢失最后的 S3 key 线索。
    if !candidates.is_empty() && s3.is_none() {
        return Ok(false);
    }
    if let Some(s3) = s3 {
        for key in candidates {
            if let Err(error) = s3.delete_object(key).await {
                tracing::warn!(key, error = %error, "S3 日志归档清理失败，保留元数据待重试");
                return Ok(false);
            }
        }
    }
    if archive.backend == "s3" {
        let Some(s3) = s3 else { return Ok(false) };
        for key in [archive.temp_path, Some(archive.path)]
            .into_iter()
            .flatten()
        {
            if let Err(error) = s3.delete_object(key).await {
                tracing::warn!(key, error = %error, "S3 日志归档清理失败，保留元数据待重试");
                return Ok(false);
            }
        }
        return Ok(true);
    }
    for candidate in [archive.path, archive.index_path] {
        match tokio::fs::remove_file(candidate).await {
            Ok(()) => report.log_archive_files_deleted += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(StoreError::Io(e)),
        }
    }
    Ok(true)
}

async fn archive_candidates<'e, E>(
    executor: E,
    job_id: i64,
    attempt: i32,
) -> Result<Vec<String>, StoreError>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    Ok(sqlx::query_scalar(
        "SELECT key FROM log_archive_publish_candidates WHERE job_id=$1 AND attempt=$2",
    )
    .bind(job_id)
    .bind(attempt)
    .fetch_all(executor)
    .await?)
}

/// 手动删构建的数据裁剪（REST DELETE 端点消费）：立即删除该构建的日志与
/// 本地产物（文件 + 元数据）并回收空目录；其它后端记录保留给各自的异步
/// 删除流程。构建记录（builds/jobs 行）保留（ADR-0013/0026 语义）。构建
/// 不存在也返回空报告（幂等）。
pub async fn delete_build_data(
    pool: &PgPool,
    artifacts_root: &Path,
    build_id: i64,
) -> Result<CleanupReport, StoreError> {
    delete_build_data_with_s3(pool, artifacts_root, build_id, None).await
}

/// 手动删除构建时清理所有可用后端；S3 暂不可用的行保留供每日重试。
pub async fn delete_build_data_with_s3(
    pool: &PgPool,
    artifacts_root: &Path,
    build_id: i64,
    s3: Option<&S3Client>,
) -> Result<CleanupReport, StoreError> {
    purge_build(pool, artifacts_root, build_id, s3, true, None).await
}

/// 单个构建的数据裁剪：删本地后端的磁盘产物文件 → 删 logs 行 + 本地产物
/// 元数据行（一事务）→ 回收空构建目录。其它后端不对应 Server 本地路径，
/// 由各自的删除流程处理。
async fn purge_build(
    pool: &PgPool,
    artifacts_root: &Path,
    build_id: i64,
    s3: Option<&S3Client>,
    include_archives: bool,
    cutoff: Option<i64>,
) -> Result<CleanupReport, StoreError> {
    let mut report = CleanupReport::default();
    // Serialise with local uploads on this build before deciding which files may be removed.
    let _guard = sisyphus_storage::postgres::lock_object_scope(build_id).await;

    // Commit the terminal-build decision and lost tombstones before touching external
    // bytes. Partial object/file deletion is represented by retained metadata and can
    // be retried; no database transaction spans an external system operation.
    let (archives, paths, artifact_ids) = {
        let mut tx = pool.begin().await?;
        let status: Option<String> =
            sqlx::query_scalar("SELECT status FROM builds WHERE id=$1 FOR NO KEY UPDATE")
                .bind(build_id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(status) = status else {
            return Ok(report);
        };
        if !BuildStatus::parse(&status)?.is_terminal() {
            return Err(StoreError::Conflict("运行中或排队中构建不可清理".into()));
        }
        if let Some(cutoff) = cutoff {
            let latest: Option<i64> = sqlx::query_scalar(
                "SELECT MAX(last) FROM (SELECT created_at AS last FROM logs WHERE build_id=$1
                 UNION ALL SELECT created_at AS last FROM artifacts WHERE build_id=$1 AND backend='local') activity")
                .bind(build_id).fetch_one(&mut *tx).await?;
            if latest.is_none_or(|value| value >= cutoff) {
                return Ok(report);
            }
        }

        if include_archives {
            // 先固化清理决定，包括尚未到达 Server 的终态日志；迟到补传不得复活。
            sqlx::query(
                "INSERT INTO log_archives (job_id, attempt, state, path, index_path, created_at,
                execution_finished_at, lost_reason, lost_at)
                SELECT id, attempt, 'lost', '', '', $1, finished_at, 'build_data_cleaned', $2 FROM jobs
                WHERE build_id=$3 AND status NOT IN ('running', 'unknown', 'queued')
                ON CONFLICT(job_id, attempt) DO UPDATE SET state='lost',
                lost_reason=COALESCE(log_archives.lost_reason, 'build_data_cleaned'),
                lost_at=COALESCE(log_archives.lost_at, excluded.lost_at)",
            )
            .bind(super::now_ms())
            .bind(super::now_ms())
            .bind(build_id)
            .execute(&mut *tx)
            .await?;
            sqlx::query("UPDATE log_archives SET state='lost', lost_reason=COALESCE(lost_reason, 'build_data_cleaned'),
                lost_at=COALESCE(lost_at, $1) WHERE job_id IN (SELECT id FROM jobs WHERE build_id=$2)")
                .bind(super::now_ms()).bind(build_id).execute(&mut *tx).await?;
        }

        let archive_rows = sqlx::query_as::<_, (i64, i32, String, String, String, Option<String>)>(
            "SELECT a.job_id, a.attempt, a.path, a.index_path, a.backend, a.temp_path FROM log_archives a
             JOIN jobs j ON j.id = a.job_id WHERE j.build_id = $1 AND $2",
        )
        .bind(build_id)
        .bind(include_archives)
        .fetch_all(&mut *tx)
        .await?;
        let mut archives = Vec::with_capacity(archive_rows.len());
        for (job_id, attempt, path, index_path, backend, temp_path) in archive_rows {
            let candidates = archive_candidates(&mut *tx, job_id, attempt).await?;
            archives.push((
                job_id, attempt, path, index_path, backend, temp_path, candidates,
            ));
        }
        let paths = sqlx::query_scalar::<_, String>(
            "SELECT path FROM artifacts WHERE build_id = $1 AND backend = 'local'",
        )
        .bind(build_id)
        .fetch_all(&mut *tx)
        .await?;
        let artifact_ids = sqlx::query_scalar::<_, i64>(
            "SELECT id FROM artifacts WHERE build_id = $1 AND backend = 'local'",
        )
        .bind(build_id)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        (archives, paths, artifact_ids)
    };

    let mut cleaned = Vec::new();
    for (job_id, attempt, path, index_path, backend, temp_path, candidates) in &archives {
        if delete_archive_bytes(
            candidates,
            ArchiveBytes {
                backend,
                path,
                index_path,
                temp_path: temp_path.as_deref(),
            },
            s3,
            &mut report,
        )
        .await?
        {
            cleaned.push((*job_id, *attempt));
            tracing::debug!(build_id, job_id, "已删除任务日志归档文件");
        }
    }

    // 产物字节先删。path 可能包含任务 attempt 隔离键，不能再由 public name
    // 反推；旧行 path 同样是 build/name 形式，直接按根拼接兼容两者。
    for relative in &paths {
        let path = artifacts_root.join(relative);
        match tokio::fs::remove_file(&path).await {
            Ok(()) => report.artifact_files_deleted += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // 元数据有行但磁盘已无（上传半截/外部删除）：不炸，照删元数据。
                tracing::trace!(build_id, artifact = %relative, "产物磁盘文件已不存在");
            }
            Err(e) => {
                return Err(StoreError::Io(e));
            }
        }
    }

    // 日志 chunk + 产物元数据行：外部删除完成后再用短事务清理登记。
    let mut tx = pool.begin().await?;
    let logs = sqlx::query("DELETE FROM logs WHERE build_id = $1")
        .bind(build_id)
        .execute(&mut *tx)
        .await?;
    let mut artifact_meta_deleted = 0;
    for artifact_id in artifact_ids {
        artifact_meta_deleted += sqlx::query(
            "DELETE FROM artifacts WHERE id = $1 AND build_id = $2 AND backend = 'local'",
        )
        .bind(artifact_id)
        .bind(build_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    }
    let mut archives_deleted = 0;
    for (job_id, attempt) in cleaned {
        archives_deleted += sqlx::query(
            "UPDATE log_archives SET index_json=NULL, temp_path=NULL WHERE job_id=$1 AND attempt=$2",
        )
        .bind(job_id)
        .bind(attempt)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    }
    tx.commit().await?;
    report.logs_deleted = logs.rows_affected() as i64;
    report.artifact_meta_deleted = artifact_meta_deleted as i64;
    report.log_archives_deleted = archives_deleted as i64;

    // 空目录回收：仅当目录已空（全部产物删净）才移除；非空/不存在忽略——
    // 绝不误删非本构建数据（目录即 build_id，命名空间隔离）。
    if !paths.is_empty() {
        let dir = artifacts_root.join(build_id.to_string());
        match tokio::fs::remove_dir(&dir).await {
            Ok(()) => report.empty_dirs_reclaimed += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => {
                // 目录内残留（乱入文件/临时文件）：留待人工/下一轮，不删数据。
                tracing::trace!(build_id, "产物目录非空，不回收");
            }
            Err(e) => return Err(StoreError::Io(e)),
        }
    }

    Ok(report)
}
