//! PostgreSQL artifact metadata and directory manifests. Bodies stay in local/S3 storage.

use crate::{
    artifacts::{ArtifactBackend, ArtifactMeta, ArtifactMetaRepo, ArtifactState},
    database::StoreError,
};
use sqlx::{PgPool, Postgres, QueryBuilder};

/// PostgreSQL 产物元数据仓储。
#[derive(Debug, Clone)]
pub struct ArtifactMetadataRepo {
    pool: PgPool,
    /// 保留期天数（config `[retention]` 合并后的全局值，默认 30，ADR-0013；
    /// 上传完成记行的 `retention_until = 落库时刻 + 保留期`，每日清理扫描消费）。
    retention_days: i64,
}

/// Serialises publication and retention of a build's objects.
pub struct BuildWriteGuard {
    _lock: tokio::sync::OwnedMutexGuard<()>,
}

/// 列表条目（含上传时刻——[`ArtifactMeta`] 缝不含时间列，API 列表面消费）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactMetaEntry {
    /// 产物元数据（名/路径/大小/校验和）。
    pub meta: ArtifactMeta,
    /// 上传时刻（Unix 毫秒；重跑同名再传刷新）。
    pub created_at: i64,
}

/// 一级制品库查询的扁平行。
///
/// 产物集的目录条目与旧式单文件产物统一成同一查询面，调用方再根据
/// `kind` 组装下载链接。查询只返回 ready 的 S3 正文；历史本地产物由
/// [`ArtifactMetadataRepo::count_local_artifacts`] 单独统计，用于 UI 的兼容提示。
#[allow(missing_docs)]
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ArtifactRepositoryItemRow {
    /// `artifact_sets.id` 或 `artifacts.id`。
    pub item_id: i64,
    /// `file`（旧式单文件）或 `set_entry`（目录产物集条目）。
    pub kind: String,
    pub project_id: i64,
    pub project_name: String,
    pub pipeline_name: String,
    pub build_id: i64,
    pub build_number: i64,
    pub job_id: Option<i64>,
    pub job_name: Option<String>,
    pub attempt: Option<i32>,
    /// 目录产物集名称；旧式单文件为空。
    pub set_name: Option<String>,
    /// 用户可见名称（单文件名或清单相对路径）。
    pub name: String,
    pub size: i64,
    pub sha256: String,
    pub executable: bool,
    pub backend: String,
    /// 正文可用状态；一级制品库当前只返回 ready 的 S3 条目。
    pub availability: String,
    pub created_at: i64,
    /// 目录条目对应的内部对象名；目录本身为空。
    pub artifact_name: Option<String>,
}

/// 一级制品库过滤条件。
#[allow(missing_docs)]
#[derive(Debug, Clone, Default)]
pub struct ArtifactRepositoryFilter {
    pub project: Option<String>,
    pub pipeline: Option<String>,
    pub build: Option<i64>,
    pub job: Option<String>,
    pub attempt: Option<i32>,
    pub name: Option<String>,
}

fn append_repository_filter(query: &mut QueryBuilder<Postgres>, filter: &ArtifactRepositoryFilter) {
    if let Some(project) = filter.project.as_deref().filter(|value| !value.is_empty()) {
        query.push(" AND project_name = ").push_bind(project);
    }
    if let Some(pipeline) = filter.pipeline.as_deref().filter(|value| !value.is_empty()) {
        query.push(" AND pipeline_name = ").push_bind(pipeline);
    }
    if let Some(build) = filter.build {
        query.push(" AND build_number = ").push_bind(build);
    }
    if let Some(job) = filter.job.as_deref().filter(|value| !value.is_empty()) {
        query.push(" AND job_name = ").push_bind(job);
    }
    if let Some(attempt) = filter.attempt {
        query.push(" AND attempt = ").push_bind(attempt);
    }
    if let Some(name) = filter.name.as_deref().filter(|value| !value.is_empty()) {
        query
            .push(" AND (name LIKE ")
            .push_bind(format!("%{name}%"))
            .push(" OR set_name LIKE ")
            .push_bind(format!("%{name}%"))
            .push(")");
    }
}

/// 目录清单条目的支持类型。
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    sqlx::Type,
    serde::Serialize,
    serde::Deserialize,
    utoipa::ToSchema,
)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum ArtifactEntryKind {
    /// 普通文件。
    File,
    /// 普通目录。
    Directory,
}

/// 完整清单的发布状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type, serde::Serialize, utoipa::ToSchema)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum ArtifactSetState {
    /// 全部正文尚未核验完成。
    Pending,
    /// 全部正文核验完成，可以整体消费。
    Ready,
}

/// 一次任务 attempt 的完整目录产物清单及发布状态。
#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct ArtifactSetRow {
    /// Server 分配的稳定集合 ID。
    pub id: i64,
    /// 所属构建。
    pub build_id: i64,
    /// 上传任务行 ID。
    pub job_id: i64,
    /// 上传 attempt。
    pub attempt: i32,
    /// 任务声明的产物名。
    pub name: String,
    /// 发布状态：pending 或 ready。
    pub state: ArtifactSetState,
    /// 创建时间（Unix 毫秒）。
    pub created_at: i64,
}

/// 清单内的普通文件或目录；内部文件名不作为授权凭据。
#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct ArtifactSetEntry {
    /// 规范化的目录相对路径。
    pub path: String,
    /// file 或 directory。
    pub kind: ArtifactEntryKind,
    /// 字节数；目录为零。
    pub size: i64,
    /// 小写 SHA-256；目录为空。
    pub sha256: String,
    /// 是否保留 Unix 可执行位。
    pub executable: bool,
    /// Server 分配的私有字节对象名；目录为空。
    pub artifact_name: Option<String>,
}

pub use super::repository::MultipartUploadRow;

/// 数据库行的具名形态；统一查询 `created_at`，避免多套长元组依赖列序。
#[derive(sqlx::FromRow)]
struct ArtifactRow {
    build_id: i64,
    job_id: Option<i64>,
    attempt: Option<i32>,
    backend: String,
    state: String,
    name: String,
    path: String,
    size: i64,
    sha256: String,
    created_at: i64,
}

impl ArtifactRow {
    fn into_meta(self) -> Result<ArtifactMeta, StoreError> {
        Ok(ArtifactMeta {
            build_id: self.build_id,
            job_id: self.job_id,
            attempt: self.attempt,
            backend: ArtifactBackend::try_from(self.backend.as_str())?,
            state: ArtifactState::try_from(self.state.as_str())?,
            name: self.name,
            path: self.path,
            size: self.size as u64,
            sha256: self.sha256,
        })
    }

    fn into_entry(self) -> Result<ArtifactMetaEntry, StoreError> {
        let created_at = self.created_at;
        Ok(ArtifactMetaEntry {
            meta: self.into_meta()?,
            created_at,
        })
    }
}

impl ArtifactMetadataRepo {
    /// Hold the build lock used by retention while publishing bytes and metadata.
    pub async fn lock_build_writes(&self, build_id: i64) -> Result<BuildWriteGuard, StoreError> {
        let lock = sisyphus_storage::postgres::lock_object_scope(build_id).await;
        let deleting: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM artifact_deletions d JOIN builds b ON b.id=$1
             WHERE d.state!='completed' AND ((d.scope='build' AND d.build_id=b.id)
               OR (d.scope='project' AND d.project_id=b.project_id)))
             OR NOT EXISTS(SELECT 1 FROM builds b JOIN projects p ON p.id=b.project_id
               WHERE b.id=$1 AND p.lifecycle='active')",
        )
        .bind(build_id)
        .fetch_one(&self.pool)
        .await?;
        if deleting {
            return Err(StoreError::Conflict("构建数据正在删除".into()));
        }
        Ok(BuildWriteGuard { _lock: lock })
    }

    /// 按任务 attempt 查询 pending/ready 元数据，避免同名产物跨任务串读。
    pub async fn find_including_pending_for_job(
        &self,
        build_id: i64,
        job_id: i64,
        attempt: i32,
        name: &str,
    ) -> Result<Option<ArtifactMeta>, StoreError> {
        let row = sqlx::query_as::<_, ArtifactRow>(
            "SELECT build_id, job_id, attempt, backend, state, name, path, size, sha256,
                    created_at FROM artifacts
             WHERE build_id = $1 AND job_id = $2 AND attempt = $3 AND name = $4",
        )
        .bind(build_id)
        .bind(job_id)
        .bind(attempt)
        .bind(name)
        .fetch_optional(&self.pool)
        .await?;
        row.map(ArtifactRow::into_meta).transpose()
    }

    /// 按构建内来源任务与 attempt 精确定位依赖产物。
    pub async fn find_for_job(
        &self,
        build_id: i64,
        job_id: i64,
        attempt: i32,
        name: &str,
    ) -> Result<Option<ArtifactMeta>, StoreError> {
        let row = sqlx::query_as::<_, ArtifactRow>(
            "SELECT build_id, job_id, attempt, backend, state, name, path, size, sha256,
                    created_at FROM artifacts
             WHERE build_id = $1 AND job_id = $2 AND attempt = $3 AND name = $4
               AND state != 'pending'",
        )
        .bind(build_id)
        .bind(job_id)
        .bind(attempt)
        .bind(name)
        .fetch_optional(&self.pool)
        .await?;
        row.map(ArtifactRow::into_meta).transpose()
    }

    /// 创建不可变清单；同一 attempt 重试必须提供完全相同的条目。
    pub async fn create_set(
        &self,
        build_id: i64,
        job_id: i64,
        attempt: i32,
        name: &str,
        entries: &[ArtifactSetEntry],
    ) -> Result<(ArtifactSetRow, Vec<ArtifactSetEntry>), StoreError> {
        let mut tx = self.pool.begin().await?;
        let inserted = sqlx::query("INSERT INTO artifact_sets (build_id, job_id, attempt, name, state, created_at)
                     VALUES ($1, $2, $3, $4, 'pending', $5) ON CONFLICT (job_id, attempt, name) DO NOTHING")
            .bind(build_id).bind(job_id).bind(attempt).bind(name)
            .bind(crate::database::now_ms()).execute(&mut *tx).await?.rows_affected() != 0;
        let set = sqlx::query_as::<_, ArtifactSetRow>(
            "SELECT id, build_id, job_id, attempt, name, state, created_at FROM artifact_sets
             WHERE job_id = $1 AND attempt = $2 AND name = $3",
        )
        .bind(job_id)
        .bind(attempt)
        .bind(name)
        .fetch_one(&mut *tx)
        .await?;
        let existing = sqlx::query_as::<_, ArtifactSetEntry>(
            "SELECT path, kind, size, sha256, executable, artifact_name FROM artifact_set_entries
             WHERE set_id = $1 ORDER BY path",
        )
        .bind(set.id)
        .fetch_all(&mut *tx)
        .await?;
        if inserted {
            for (index, entry) in entries.iter().enumerate() {
                // Internal names cannot collide with declared names or other attempts.
                let internal = (entry.kind == ArtifactEntryKind::File)
                    .then(|| format!(".set-{}-{index}", set.id));
                sqlx::query(
                    "INSERT INTO artifact_set_entries
                             (set_id, path, kind, size, sha256, executable, artifact_name)
                             VALUES ($1, $2, $3, $4, $5, $6, $7)",
                )
                .bind(set.id)
                .bind(&entry.path)
                .bind(entry.kind)
                .bind(entry.size)
                .bind(&entry.sha256)
                .bind(entry.executable)
                .bind(internal)
                .execute(&mut *tx)
                .await?;
            }
        } else if existing.len() != entries.len()
            || existing.iter().zip(entries).any(|(a, b)| {
                a.path != b.path
                    || a.kind != b.kind
                    || a.size != b.size
                    || a.sha256 != b.sha256
                    || a.executable != b.executable
            })
        {
            return Err(StoreError::Invalid("重试清单与已有产物集不一致".into()));
        }
        let actual = sqlx::query_as::<_, ArtifactSetEntry>(
            "SELECT path, kind, size, sha256, executable, artifact_name FROM artifact_set_entries
             WHERE set_id = $1 ORDER BY path",
        )
        .bind(set.id)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((set, actual))
    }

    /// 查询当前构建、任务、attempt 的清单文件，仅允许 pending 集合写入。
    pub async fn pending_set_file(
        &self,
        build_id: i64,
        job_id: i64,
        attempt: i32,
        artifact_name: &str,
    ) -> Result<Option<ArtifactSetEntry>, StoreError> {
        Ok(sqlx::query_as(
            "SELECT e.path, e.kind, e.size, e.sha256, e.executable, e.artifact_name FROM artifact_set_entries e
                           JOIN artifact_sets s ON s.id = e.set_id
                           WHERE e.artifact_name = $1 AND s.state = 'pending'
                             AND s.build_id = $2 AND s.job_id = $3 AND s.attempt = $4 AND e.kind = 'file'",
        )
        .bind(artifact_name)
        .bind(build_id).bind(job_id).bind(attempt)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// 列出已经完整发布的目录产物，包括历史 attempt。
    pub async fn list_sets(&self, build_id: i64) -> Result<Vec<ArtifactSetRow>, StoreError> {
        Ok(sqlx::query_as(
            "SELECT s.id, s.build_id, s.job_id, s.attempt, s.name, s.state, s.created_at
             FROM artifact_sets s
             WHERE s.build_id = $1 AND s.state = 'ready'
               AND NOT EXISTS (
                   SELECT 1 FROM artifact_deletions d
                   JOIN builds b ON b.id = s.build_id
                   WHERE d.state != 'completed'
                     AND ((d.scope = 'build' AND d.build_id = s.build_id)
                       OR (d.scope = 'project' AND d.project_id = b.project_id)
                       OR (d.scope = 'set' AND d.set_id = s.id))
               )
             ORDER BY s.id",
        )
        .bind(build_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// 按稳定 ID 查询集合；调用方负责归属授权。
    pub async fn set(&self, set_id: i64) -> Result<Option<ArtifactSetRow>, StoreError> {
        Ok(sqlx::query_as(
            "SELECT s.id, s.build_id, s.job_id, s.attempt, s.name, s.state, s.created_at
             FROM artifact_sets s
             WHERE s.id = $1
               AND NOT EXISTS (
                   SELECT 1 FROM artifact_deletions d
                   JOIN builds b ON b.id = s.build_id
                   WHERE d.state != 'completed'
                     AND ((d.scope = 'build' AND d.build_id = s.build_id)
                       OR (d.scope = 'project' AND d.project_id = b.project_id)
                       OR (d.scope = 'set' AND d.set_id = s.id))
               )",
        )
        .bind(set_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// 按任务 attempt 与声明名查询集合，用于防止文件/目录命名空间碰撞。
    pub async fn set_by_name(
        &self,
        job_id: i64,
        attempt: i32,
        name: &str,
    ) -> Result<Option<ArtifactSetRow>, StoreError> {
        Ok(sqlx::query_as(
            "SELECT id, build_id, job_id, attempt, name, state, created_at FROM artifact_sets
                           WHERE job_id = $1 AND attempt = $2 AND name = $3",
        )
        .bind(job_id)
        .bind(attempt)
        .bind(name)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// 按相对路径顺序读取不可变清单。
    pub async fn set_entries(&self, set_id: i64) -> Result<Vec<ArtifactSetEntry>, StoreError> {
        Ok(sqlx::query_as(
            "SELECT path, kind, size, sha256, executable, artifact_name
                           FROM artifact_set_entries WHERE set_id = $1 ORDER BY path",
        )
        .bind(set_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// 在事务内验证全部文件归属、字节数和摘要，然后整体发布。
    pub async fn publish_set(&self, set_id: i64) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        let missing: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM artifact_set_entries e JOIN artifact_sets s ON s.id = e.set_id
             LEFT JOIN artifacts a
             ON a.name = e.artifact_name AND a.state = 'ready'
                AND a.build_id = s.build_id AND a.job_id = s.job_id AND a.attempt = s.attempt
             WHERE e.set_id = $1 AND e.kind = 'file'
               AND (a.id IS NULL OR a.size != e.size OR a.sha256 != e.sha256)",
        )
        .bind(set_id)
        .fetch_one(&mut *tx)
        .await?;
        if missing != 0 {
            return Err(StoreError::Invalid(format!(
                "产物集还有 {missing} 个文件未完成校验"
            )));
        }
        sqlx::query("UPDATE artifact_sets SET state = 'ready' WHERE id = $1 AND state = 'pending'")
            .bind(set_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
    /// 从既有池装配（表已由迁移建好）。`retention_days` 为全局保留期天数
    /// （config `[retention]` 合并值；与日志共享 per-build 保留期，ADR-0013）。
    pub fn new(pool: PgPool, retention_days: i64) -> Self {
        Self {
            pool,
            retention_days: retention_days.max(1),
        }
    }

    /// 列出调用者可见项目中的 S3 产物。
    ///
    /// 目录产物集按清单条目展开，保留目录（目录没有正文对象）以便 UI
    /// 原样浏览；只有至少包含一个 S3 文件的集合才会进入一级制品库。
    /// 历史本地产物不混入结果，避免把未配置/旧后端误当成一级入口内容。
    pub async fn list_repository_items(
        &self,
        project_ids: &[i64],
        filter: &ArtifactRepositoryFilter,
    ) -> Result<Vec<ArtifactRepositoryItemRow>, StoreError> {
        if project_ids.is_empty() {
            return Ok(Vec::new());
        }

        let mut query = QueryBuilder::<Postgres>::new(
            r#"WITH items AS (
                SELECT a.id AS item_id, 'file' AS kind, p.id AS project_id, p.name AS project_name,
                       b.pipeline_name, b.id AS build_id, b.number AS build_number,
                       a.job_id AS job_id, j.name AS job_name, a.attempt AS attempt,
                       NULL AS set_name, a.name AS name, a.size AS size, a.sha256 AS sha256,
                       FALSE AS executable, a.backend AS backend, 'ready' AS availability, a.created_at AS created_at,
                       NULL AS artifact_name
                FROM artifacts a
                JOIN builds b ON b.id = a.build_id
                JOIN projects p ON p.id = b.project_id
                LEFT JOIN jobs j ON j.id = a.job_id
                WHERE a.state = 'ready' AND a.backend = 's3' AND a.name NOT LIKE '.set-%'
                UNION ALL
                SELECT s.id AS item_id, 'set_entry' AS kind, p.id AS project_id, p.name AS project_name,
                       b.pipeline_name, b.id AS build_id, b.number AS build_number,
                       s.job_id AS job_id, j.name AS job_name, s.attempt AS attempt,
                       s.name AS set_name, e.path AS name, e.size AS size, e.sha256 AS sha256,
                       e.executable AS executable, COALESCE(a.backend, 's3') AS backend, 'ready' AS availability,
                       s.created_at AS created_at, e.artifact_name AS artifact_name
                FROM artifact_sets s
                JOIN artifact_set_entries e ON e.set_id = s.id
                JOIN jobs j ON j.id = s.job_id
                JOIN builds b ON b.id = s.build_id
                JOIN projects p ON p.id = b.project_id
                LEFT JOIN artifacts a ON a.build_id = s.build_id AND a.name = e.artifact_name
                    AND a.job_id = s.job_id AND a.attempt = s.attempt AND a.state = 'ready'
                WHERE s.state = 'ready'
                  AND (a.backend = 's3' OR (e.kind = 'directory' AND EXISTS (
                      SELECT 1 FROM artifact_set_entries ef
                      JOIN artifacts af ON af.build_id = s.build_id AND af.name = ef.artifact_name
                          AND af.job_id = s.job_id AND af.attempt = s.attempt
                      WHERE ef.set_id = s.id AND ef.kind = 'file' AND af.state = 'ready' AND af.backend = 's3'
                  )))
            ) SELECT item_id, kind, project_id, project_name, pipeline_name, build_id, build_number,
                     job_id, job_name, attempt, set_name, name, size, sha256, executable, backend, availability,
                     created_at, artifact_name FROM items WHERE project_id IN ("#,
        );
        {
            let mut separated = query.separated(", ");
            for id in project_ids {
                separated.push_bind(id);
            }
        }
        query.push(")");
        append_repository_filter(&mut query, filter);
        query.push(" ORDER BY project_name, pipeline_name, build_number DESC, job_name, attempt, set_name, name");

        Ok(query
            .build_query_as::<ArtifactRepositoryItemRow>()
            .fetch_all(&self.pool)
            .await?)
    }

    /// 统计可见项目中的历史本地产物，用于一级入口的混合后端提示。
    pub async fn count_local_artifacts(&self, project_ids: &[i64]) -> Result<i64, StoreError> {
        if project_ids.is_empty() {
            return Ok(0);
        }
        let mut query = QueryBuilder::<Postgres>::new(
            "SELECT COUNT(*) FROM artifacts a JOIN builds b ON b.id = a.build_id
             WHERE a.backend = 'local' AND a.state != 'pending' AND b.project_id IN (",
        );
        {
            let mut separated = query.separated(", ");
            for id in project_ids {
                separated.push_bind(id);
            }
        }
        query.push(")");
        Ok(query.build_query_scalar().fetch_one(&self.pool).await?)
    }

    /// 列出一次构建的全部产物（含上传时刻，按名排序）——构建详情页产物
    /// 列表消费（[`ArtifactMetaRepo::list_by_build`] 缝不含时间列，此处是
    /// 查询面冗余列的同层扩展，不破缝契约）。
    pub async fn list_with_created_at(
        &self,
        build_id: i64,
    ) -> Result<Vec<ArtifactMetaEntry>, StoreError> {
        let rows = sqlx::query_as::<_, ArtifactRow>(
            "SELECT a.build_id, a.job_id, a.attempt, a.backend, a.state, a.name, a.path,
                    a.size, a.sha256, a.created_at FROM artifacts a
             WHERE a.build_id = $1 AND a.state != 'pending' AND a.name NOT LIKE '.set-%'
               AND NOT EXISTS (
                   SELECT 1 FROM artifact_deletions d
                   JOIN builds b ON b.id = a.build_id
                   WHERE d.state != 'completed'
                     AND ((d.scope = 'build' AND d.build_id = a.build_id)
                       OR (d.scope = 'project' AND d.project_id = b.project_id))
               )
             ORDER BY a.name",
        )
        .bind(build_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(ArtifactRow::into_entry)
            .collect::<Result<Vec<_>, StoreError>>()
    }

    /// 含 pending 的按名查询（grant/complete 复用同一 pending 行）。
    pub async fn find_including_pending(
        &self,
        build_id: i64,
        name: &str,
    ) -> Result<Option<ArtifactMeta>, StoreError> {
        let row = sqlx::query_as::<_, ArtifactRow>(
            "SELECT build_id, job_id, attempt, backend, state, name, path, size, sha256,
                    created_at
             FROM artifacts
             WHERE build_id = $1 AND name = $2",
        )
        .bind(build_id)
        .bind(name)
        .fetch_optional(&self.pool)
        .await?;
        row.map(ArtifactRow::into_meta).transpose()
    }

    /// 查询本次任务 attempt 已签发/发布的其它产物大小之和。
    pub async fn other_upload_bytes(
        &self,
        job_id: i64,
        attempt: i32,
        name: &str,
    ) -> Result<u64, StoreError> {
        let total: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(size), 0)::bigint FROM artifacts
             WHERE job_id = $1 AND attempt = $2 AND name != $3",
        )
        .bind(job_id)
        .bind(attempt)
        .bind(name)
        .fetch_one(&self.pool)
        .await?;
        Ok(total.max(0) as u64)
    }

    /// 记录或替换 multipart 会话（同 build/job/attempt/name 的重试复用一个槽位）。
    pub async fn record_multipart(&self, row: &MultipartUploadRow) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO artifact_multipart_uploads
                (build_id, name, job_id, attempt, object_key, upload_id, size,
                 part_size, completed, expires_at, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
            ON CONFLICT (build_id, job_id, attempt, name) DO UPDATE SET
               job_id = excluded.job_id, attempt = excluded.attempt,
               object_key = excluded.object_key, upload_id = excluded.upload_id,
               size = excluded.size, part_size = excluded.part_size,
               completed = excluded.completed,
               expires_at = excluded.expires_at, created_at = excluded.created_at",
        )
        .bind(row.build_id)
        .bind(&row.name)
        .bind(row.job_id)
        .bind(row.attempt)
        .bind(&row.object_key)
        .bind(&row.upload_id)
        .bind(row.size as i64)
        .bind(row.part_size as i64)
        .bind(row.completed)
        .bind(row.expires_at)
        .bind(crate::database::now_ms())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 查询一个产物当前的 multipart 会话。
    pub async fn find_multipart(
        &self,
        build_id: i64,
        job_id: i64,
        attempt: i32,
        name: &str,
    ) -> Result<Option<MultipartUploadRow>, StoreError> {
        let row = sqlx::query_as::<_, MultipartUploadDbRow>(
            "SELECT build_id, name, job_id, attempt, object_key, upload_id, size,
                    part_size, completed, expires_at
             FROM artifact_multipart_uploads WHERE build_id = $1 AND job_id = $2 AND attempt = $3 AND name = $4",
        )
        .bind(build_id)
        .bind(job_id)
        .bind(attempt)
        .bind(name)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    /// 列出已过期会话，供后台与请求路径 abort。
    pub async fn list_expired_multipart(
        &self,
        now: i64,
    ) -> Result<Vec<MultipartUploadRow>, StoreError> {
        let rows = sqlx::query_as::<_, MultipartUploadDbRow>(
            "SELECT build_id, name, job_id, attempt, object_key, upload_id, size,
                    part_size, completed, expires_at
             FROM artifact_multipart_uploads WHERE expires_at <= $1 ORDER BY expires_at",
        )
        .bind(now)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    /// 删除已完成/已 abort 的 multipart 会话。
    pub async fn delete_multipart(
        &self,
        build_id: i64,
        job_id: i64,
        attempt: i32,
        name: &str,
    ) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM artifact_multipart_uploads WHERE build_id = $1 AND job_id = $2 AND attempt = $3 AND name = $4")
            .bind(build_id)
            .bind(job_id)
            .bind(attempt)
            .bind(name)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 只清理仍匹配这个过期 upload id 的会话与 pending 行；事务保证二者
    /// 同步移除，避免后台扫描误删并发重新签发的新会话。
    pub async fn cleanup_expired_multipart(
        &self,
        row: &MultipartUploadRow,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        let removed = sqlx::query(
            "DELETE FROM artifact_multipart_uploads
             WHERE build_id = $1 AND name = $2 AND upload_id = $3 AND expires_at <= $4",
        )
        .bind(row.build_id)
        .bind(&row.name)
        .bind(&row.upload_id)
        .bind(crate::database::now_ms())
        .execute(&mut *tx)
        .await?;
        if removed.rows_affected() == 1 {
            sqlx::query(
                "DELETE FROM artifacts
                 WHERE build_id = $1 AND name = $2 AND job_id = $3 AND attempt = $4
                   AND state = 'pending'",
            )
            .bind(row.build_id)
            .bind(&row.name)
            .bind(row.job_id)
            .bind(row.attempt)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// 标记临时 multipart 对象已完成，允许 complete 请求重试复制与校验。
    pub async fn mark_multipart_completed(
        &self,
        build_id: i64,
        job_id: i64,
        attempt: i32,
        name: &str,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE artifact_multipart_uploads SET completed = TRUE
             WHERE build_id = $1 AND job_id = $2 AND attempt = $3 AND name = $4",
        )
        .bind(build_id)
        .bind(job_id)
        .bind(attempt)
        .bind(name)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[derive(sqlx::FromRow)]
struct MultipartUploadDbRow {
    build_id: i64,
    name: String,
    job_id: i64,
    attempt: i32,
    object_key: String,
    upload_id: String,
    size: i64,
    part_size: i64,
    completed: bool,
    expires_at: i64,
}

impl From<MultipartUploadDbRow> for MultipartUploadRow {
    fn from(row: MultipartUploadDbRow) -> Self {
        Self {
            build_id: row.build_id,
            name: row.name,
            job_id: row.job_id,
            attempt: row.attempt,
            object_key: row.object_key,
            upload_id: row.upload_id,
            size: row.size.max(0) as u64,
            part_size: row.part_size.max(0) as u64,
            completed: row.completed,
            expires_at: row.expires_at,
        }
    }
}

impl ArtifactMetadataRepo {
    /// Persist a local pending/restoration transition without restarting its lifetime.
    pub(crate) async fn record_local_transition(
        &self,
        meta: &ArtifactMeta,
    ) -> Result<(), StoreError> {
        self.record_metadata(meta, true).await
    }

    async fn record_metadata(
        &self,
        meta: &ArtifactMeta,
        preserve_lifetime: bool,
    ) -> Result<(), StoreError> {
        // 带任务归属的行按 (build, job, attempt, name) 唯一；legacy 行继续
        // 保持 (build, name) 覆盖兼容。retention 自落库时刻起保留期（全局
        // 配置，默认 30 天，ADR-0013/B5-T6）。
        let now = crate::database::now_ms();
        // S3 新产物默认永久保留（ADR-0026）；本地仍按全局天数。
        let retention_until = match meta.backend {
            ArtifactBackend::S3 => i64::MAX,
            ArtifactBackend::Local => now + self.retention_days * 24 * 60 * 60 * 1000,
        };
        // 旧调用面没有任务归属，沿用历史 (build, name) 覆盖语义；新任务行
        // 使用完整四元组约束，允许同构建不同任务声明同名产物。
        if meta.job_id.is_none() || meta.attempt.is_none() {
            sqlx::query(
                "DELETE FROM artifacts WHERE build_id = $1 AND name = $2 AND job_id IS NULL",
            )
            .bind(meta.build_id)
            .bind(&meta.name)
            .execute(&self.pool)
            .await?;
        }
        let query = if meta.job_id.is_some() && meta.attempt.is_some() {
            sqlx::query(
                "INSERT INTO artifacts
                (build_id, job_id, attempt, backend, state, name, path, size, sha256,
                 created_at, retention_until)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
             ON CONFLICT (build_id, job_id, attempt, name) DO UPDATE SET
               job_id = excluded.job_id, attempt = excluded.attempt,
               backend = excluded.backend, state = excluded.state,
               path = excluded.path, size = excluded.size, sha256 = excluded.sha256,
               created_at = CASE WHEN $12 THEN artifacts.created_at ELSE excluded.created_at END,
               retention_until = CASE WHEN $12 THEN artifacts.retention_until ELSE excluded.retention_until END",
            )
        } else {
            sqlx::query(
                "INSERT INTO artifacts
                (build_id, job_id, attempt, backend, state, name, path, size, sha256,
                 created_at, retention_until)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
             ON CONFLICT (build_id, job_id, attempt, name) DO UPDATE SET
               backend = excluded.backend, state = excluded.state,
               path = excluded.path, size = excluded.size, sha256 = excluded.sha256,
               created_at = CASE WHEN $12 THEN artifacts.created_at ELSE excluded.created_at END,
               retention_until = CASE WHEN $12 THEN artifacts.retention_until ELSE excluded.retention_until END",
            )
        };
        query
            .bind(meta.build_id)
            .bind(meta.job_id)
            .bind(meta.attempt)
            .bind(meta.backend.as_str())
            .bind(meta.state.as_str())
            .bind(&meta.name)
            .bind(&meta.path)
            .bind(meta.size as i64)
            .bind(&meta.sha256)
            .bind(now)
            .bind(retention_until)
            .bind(preserve_lifetime)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

impl ArtifactMetaRepo for ArtifactMetadataRepo {
    async fn record(&self, meta: &ArtifactMeta) -> Result<(), StoreError> {
        self.record_metadata(meta, false).await
    }

    async fn find(&self, build_id: i64, name: &str) -> Result<Option<ArtifactMeta>, StoreError> {
        let row = sqlx::query_as::<_, ArtifactRow>(
            "SELECT a.build_id, a.job_id, a.attempt, a.backend, a.state, a.name, a.path,
                    a.size, a.sha256, a.created_at
             FROM artifacts a
             WHERE a.build_id = $1 AND a.name = $2 AND a.state != 'pending'
               AND NOT EXISTS (
                   SELECT 1 FROM artifact_deletions d
                   JOIN builds b ON b.id = a.build_id
                   WHERE d.state != 'completed'
                     AND ((d.scope = 'build' AND d.build_id = a.build_id)
                       OR (d.scope = 'project' AND d.project_id = b.project_id))
               )",
        )
        .bind(build_id)
        .bind(name)
        .fetch_optional(&self.pool)
        .await?;
        row.map(ArtifactRow::into_meta).transpose()
    }

    async fn list_by_build(&self, build_id: i64) -> Result<Vec<ArtifactMeta>, StoreError> {
        let rows = sqlx::query_as::<_, ArtifactRow>(
            "SELECT a.build_id, a.job_id, a.attempt, a.backend, a.state, a.name, a.path,
                    a.size, a.sha256, a.created_at
             FROM artifacts a
             WHERE a.build_id = $1 AND a.state != 'pending'
               AND NOT EXISTS (
                   SELECT 1 FROM artifact_deletions d
                   JOIN builds b ON b.id = a.build_id
                   WHERE d.state != 'completed'
                     AND ((d.scope = 'build' AND d.build_id = a.build_id)
                       OR (d.scope = 'project' AND d.project_id = b.project_id))
               )
             ORDER BY a.name",
        )
        .bind(build_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(ArtifactRow::into_meta)
            .collect::<Result<Vec<_>, StoreError>>()
    }

    async fn set_state(
        &self,
        build_id: i64,
        name: &str,
        state: ArtifactState,
    ) -> Result<(), StoreError> {
        sqlx::query("UPDATE artifacts SET state = $1 WHERE build_id = $2 AND name = $3")
            .bind(state.as_str())
            .bind(build_id)
            .bind(name)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn set_state_for_job(
        &self,
        build_id: i64,
        job_id: i64,
        attempt: i32,
        name: &str,
        state: ArtifactState,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE artifacts SET state = $1
             WHERE build_id = $2 AND job_id = $3 AND attempt = $4 AND name = $5",
        )
        .bind(state.as_str())
        .bind(build_id)
        .bind(job_id)
        .bind(attempt)
        .bind(name)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
