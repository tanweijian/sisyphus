//! SQLite Pipeline definition and revision repository.

use super::{StoreError, is_busy, is_unique_violation, now_ms};
pub use crate::models::projects::pipelines::*;
use sisyphus_model::pipeline::{Pipeline, Revision};
use sqlx::SqlitePool;

const MAX_SAVE_ATTEMPTS: usize = 64;

/// SQLite Pipeline definition and revision repository.
#[derive(Debug, Clone)]
pub struct PipelineRepo {
    pool: SqlitePool,
}

impl PipelineRepo {
    /// 以连接池构造。
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 列出调用者可见的跨项目流水线。
    ///
    /// 全局管理员隐含所有活动项目的 admin 权限；普通用户只看到具备任意
    /// 显式项目角色的活动项目。项目名、流水线名均参与排序，保证分页前的
    /// 全量响应在数据库调用之间保持稳定。
    pub async fn list_visible(
        &self,
        is_admin: bool,
        user_id: i64,
    ) -> Result<Vec<PipelineListItem>, StoreError> {
        let rows = if is_admin {
            sqlx::query_as::<_, (String, String, i64)>(
                "SELECT j.name, p.name, p.updated_at
                 FROM pipelines p
                 JOIN projects j ON j.id = p.project_id
                 WHERE j.lifecycle = 'active'
                 ORDER BY j.name, p.name",
            )
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query_as::<_, (String, String, i64)>(
                "SELECT j.name, p.name, p.updated_at
                 FROM pipelines p
                 JOIN projects j ON j.id = p.project_id
                 JOIN project_members m ON m.project_id = j.id
                 WHERE j.lifecycle = 'active' AND m.user_id = ?
                 ORDER BY j.name, p.name",
            )
            .bind(user_id)
            .fetch_all(&self.pool)
            .await?
        };
        Ok(rows
            .into_iter()
            .map(|(project, pipeline, updated_at)| PipelineListItem {
                project,
                pipeline,
                updated_at,
            })
            .collect())
    }

    /// 保存定义：model 校验通过后按 Revision 语义递增落库，返回新修订版本。
    ///
    /// 项目不存在返回 [`StoreError::NotFound`]；校验失败返回
    /// [`StoreError::InvalidDefinition`]（错误清单整组透传）。
    pub async fn save(
        &self,
        project: &str,
        pipeline_name: &str,
        pipeline: &Pipeline,
        operator: &str,
    ) -> Result<Revision, StoreError> {
        if let Err(errors) = sisyphus_model::validate::validate(pipeline) {
            return Err(StoreError::InvalidDefinition(errors));
        }
        let project_id = self.resolve_project_id(project).await?;
        let definition = serde_json::to_string(pipeline).map_err(StoreError::DefinitionJson)?;

        // 事务内条件更新：并发保存未命中即重试，revision 单调不回退。
        let mut last_conflict = None;
        for _ in 0..MAX_SAVE_ATTEMPTS {
            match self
                .save_once(project_id, pipeline_name, &definition, operator)
                .await
            {
                Ok(revision) => return Ok(revision),
                Err(StoreError::Conflict(e)) => last_conflict = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(StoreError::Conflict(
            last_conflict.unwrap_or_else(|| "并发保存冲突重试耗尽".into()),
        ))
    }

    /// 条件首存：仅当 `(project, pipeline)` 尚不存在时创建 revision=1。
    ///
    /// 关键语义是把项目存在性与 INSERT 放在同一原子语句中，并依赖数据库
    /// 唯一键裁决并发首存；第二个请求不会退化为 upsert，也不会触碰已有
    /// 定义或修订历史，而是返回 `PreconditionFailed`（HTTP 412）。
    pub async fn create_if_absent(
        &self,
        project: &str,
        pipeline_name: &str,
        pipeline: &Pipeline,
        operator: &str,
    ) -> Result<Revision, StoreError> {
        if let Err(errors) = sisyphus_model::validate::validate(pipeline) {
            return Err(StoreError::InvalidDefinition(errors));
        }
        let definition = serde_json::to_string(pipeline).map_err(StoreError::DefinitionJson)?;
        let now = now_ms();

        let result = sqlx::query(
            "INSERT INTO pipelines
                (project_id, name, definition, revision, operator, created_at, updated_at)
             SELECT id, ?, ?, 1, ?, ?, ? FROM projects WHERE name = ? AND lifecycle = 'active'",
        )
        .bind(pipeline_name)
        .bind(definition)
        .bind(operator)
        .bind(now)
        .bind(now)
        .bind(project)
        .execute(&self.pool)
        .await;

        match result {
            Ok(result) if result.rows_affected() == 0 => {
                Err(StoreError::NotFound(format!("项目 {project} 不存在")))
            }
            Ok(_) => Ok(Revision {
                number: 1,
                operator: operator.to_string(),
                at_ms: now,
            }),
            Err(e) if is_unique_violation(&e) => Err(StoreError::PreconditionFailed(format!(
                "流水线 {project}/{pipeline_name} 已存在"
            ))),
            Err(e) if is_busy(&e) => Err(StoreError::Conflict("条件创建遇到数据库写竞争".into())),
            Err(e) => Err(e.into()),
        }
    }

    /// 读当前定义；pipeline 不存在返回 `None`（项目不存在同样视为 `None`，
    /// 资源寻径差异由 API 层裁决）。
    pub async fn get(
        &self,
        project: &str,
        pipeline_name: &str,
    ) -> Result<Option<StoredPipeline>, StoreError> {
        let row = sqlx::query_as::<_, (String, i64, String, i64, i64)>(
            "SELECT p.definition, p.revision, p.operator, p.created_at, p.updated_at
             FROM pipelines p JOIN projects j ON j.id = p.project_id
             WHERE j.name = ? AND p.name = ? AND j.lifecycle = 'active'",
        )
        .bind(project)
        .bind(pipeline_name)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(
            |(definition, revision, operator, created_at, updated_at)| StoredPipeline {
                definition,
                revision: u32::try_from(revision)
                    .expect("schema 约束 revision 为非负且远小于 u32 上限"),
                operator,
                created_at,
                updated_at,
            },
        ))
    }

    /// 单次保存尝试：首存 INSERT（revision=1），续存条件 UPDATE（revision+1）。
    /// 数据库层的写竞争（UNIQUE 竞态、BUSY）折算为 Conflict 交外层重试。
    async fn save_once(
        &self,
        project_id: i64,
        pipeline_name: &str,
        definition: &str,
        operator: &str,
    ) -> Result<Revision, StoreError> {
        let now = now_ms();
        let mut tx = self.pool.begin().await?;
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ? AND lifecycle = 'active')",
        )
        .bind(project_id)
        .fetch_one(&mut *tx)
        .await?;
        if !active {
            return Err(StoreError::NotFound("项目已不存在或正在删除".into()));
        }

        let current: Option<(i64, i64)> =
            sqlx::query_as("SELECT id, revision FROM pipelines WHERE project_id = ? AND name = ?")
                .bind(project_id)
                .bind(pipeline_name)
                .fetch_optional(&mut *tx)
                .await?;

        let (new_number, result) = match current {
            None => {
                let result = sqlx::query(
                    "INSERT INTO pipelines
                        (project_id, name, definition, revision, operator, created_at, updated_at)
                     VALUES (?, ?, ?, 1, ?, ?, ?)",
                )
                .bind(project_id)
                .bind(pipeline_name)
                .bind(definition)
                .bind(operator)
                .bind(now)
                .bind(now)
                .execute(&mut *tx)
                .await;
                (1u32, result)
            }
            Some((id, revision)) => {
                let next = revision + 1;
                let result = sqlx::query(
                    "UPDATE pipelines
                     SET definition = ?, revision = ?, operator = ?, updated_at = ?
                     WHERE id = ? AND revision = ?",
                )
                .bind(definition)
                .bind(next)
                .bind(operator)
                .bind(now)
                .bind(id)
                .bind(revision)
                .execute(&mut *tx)
                .await;
                (
                    u32::try_from(next).expect("revision 为非负且远小于 u32 上限"),
                    result,
                )
            }
        };

        let result = match result {
            Ok(result) => result,
            // 两个并发首存撞 (project_id, name) 唯一键：一个落定，另一个重试
            // 走 UPDATE 分支——语义是 upsert，不是客户端冲突。
            Err(e) if is_unique_violation(&e) || is_busy(&e) => {
                tx.rollback().await?;
                return Err(StoreError::Conflict("并发首存撞唯一键".into()));
            }
            Err(e) => return Err(e.into()),
        };

        // 条件更新未命中：读到的 revision 已被并发保存推进，回滚重读。
        if result.rows_affected() == 0 {
            tx.rollback().await?;
            return Err(StoreError::Conflict("条件更新未命中".into()));
        }

        tx.commit().await?;
        Ok(Revision {
            number: new_number,
            operator: operator.to_string(),
            at_ms: now,
        })
    }

    /// 解析项目名为行 id；不存在返回 [`StoreError::NotFound`]。
    async fn resolve_project_id(&self, project: &str) -> Result<i64, StoreError> {
        sqlx::query_scalar("SELECT id FROM projects WHERE name = ? AND lifecycle = 'active'")
            .bind(project)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| StoreError::NotFound(format!("项目 {project} 不存在")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::repository::{NewProject, ProjectRepo, ScmType};
    use sisyphus_storage::database::SqliteDatabase;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn deleting_project_hides_and_rejects_pipeline_definitions() {
        let target = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
        let dir = crate::test_tempdir::tempdir_in(target).expect("data dir");
        let pool = SqliteDatabase::open(dir.path(), &crate::SQLITE_MIGRATIONS)
            .await
            .expect("database")
            .into_pool();
        let project = ProjectRepo::new(pool.clone())
            .create(NewProject {
                name: "legacy".into(),
                scm_type: ScmType::Git,
                scm_url: "https://example.com/repo".into(),
                default_branch: None,
            })
            .await
            .expect("project");
        let pipeline: Pipeline = serde_json::from_value(serde_json::json!({
            "name": "build",
            "stages": [{
                "name": "build",
                "jobs": [{
                    "name": "compile",
                    "steps": [{"type": "shell", "config": {"command": "echo ok"}}]
                }]
            }]
        }))
        .expect("pipeline");
        let repo = PipelineRepo::new(pool.clone());
        repo.save("legacy", "build", &pipeline, "owner")
            .await
            .expect("initial save");

        sqlx::query("UPDATE projects SET lifecycle = 'deleting' WHERE id = ?")
            .bind(project.id)
            .execute(&pool)
            .await
            .expect("begin deletion");
        assert!(repo.get("legacy", "build").await.expect("read").is_none());
        assert!(matches!(
            repo.create_if_absent("legacy", "other", &pipeline, "owner")
                .await,
            Err(StoreError::NotFound(_))
        ));
        assert!(matches!(
            repo.save("legacy", "build", &pipeline, "owner").await,
            Err(StoreError::NotFound(_))
        ));
        assert!(matches!(
            repo.save_once(project.id, "build", "{}", "owner").await,
            Err(StoreError::NotFound(_))
        ));
    }
}
