//! SQLite project metadata repository.

use super::{StoreError, is_unique_violation, now_ms};
pub use sisyphus_storage::projects::repository::{NewProject, Project, ScmType, UpdateProject};
use sqlx::SqlitePool;

/// SQLite project metadata repository.
#[derive(Debug, Clone)]
pub struct ProjectRepo {
    pool: SqlitePool,
}

impl ProjectRepo {
    /// 以连接池构造。
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 列出全部项目（按名排序，输出稳定便于测试与展示）。
    pub async fn list(&self) -> Result<Vec<Project>, StoreError> {
        let rows =
            sqlx::query_as::<_, (i64, String, String, String, Option<String>, i64, i64, i64)>(
                "SELECT p.id, p.name, p.scm_type, p.scm_url, p.default_branch,
                    p.created_at, p.updated_at, COUNT(pl.id)
             FROM projects p
             LEFT JOIN pipelines pl ON pl.project_id = p.id
             WHERE p.lifecycle = 'active'
             GROUP BY p.id
             ORDER BY p.name",
            )
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(project_from_row).collect()
    }

    /// 按可见性列项目（票 B2b-T5）：全局 admin 全量；普通用户只列自己有
    /// 角色的项目（无角色项目不可见，单查亦 404——存在性不外泄）。
    /// 按名排序与 [`Self::list`] 一致。
    pub async fn list_visible(
        &self,
        is_admin: bool,
        user_id: i64,
    ) -> Result<Vec<Project>, StoreError> {
        if is_admin {
            return self.list().await;
        }
        self.list_for_member(user_id, None).await
    }

    /// 列出调用者可管理的项目：全局 admin 隐含管理全部项目；普通用户仅列
    /// 显式角色为 `admin` 的项目。按名排序与其他项目清单一致。
    pub async fn list_manageable(
        &self,
        is_admin: bool,
        user_id: i64,
    ) -> Result<Vec<Project>, StoreError> {
        if is_admin {
            return self.list().await;
        }
        self.list_for_member(user_id, Some("admin")).await
    }

    /// 按成员关系列项目；`required_role` 为空时接受任意显式角色。
    async fn list_for_member(
        &self,
        user_id: i64,
        required_role: Option<&str>,
    ) -> Result<Vec<Project>, StoreError> {
        let rows =
            sqlx::query_as::<_, (i64, String, String, String, Option<String>, i64, i64, i64)>(
                "SELECT p.id, p.name, p.scm_type, p.scm_url, p.default_branch,
                    p.created_at, p.updated_at, COUNT(pl.id)
             FROM projects p
             JOIN project_members m ON m.project_id = p.id
             LEFT JOIN pipelines pl ON pl.project_id = p.id
             WHERE p.lifecycle = 'active' AND m.user_id = ? AND (? IS NULL OR m.role = ?)
             GROUP BY p.id
             ORDER BY p.name",
            )
            .bind(user_id)
            .bind(required_role)
            .bind(required_role)
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(project_from_row).collect()
    }

    /// 创建项目；项目名已存在返回 [`StoreError::Unique`]。
    pub async fn create(&self, input: NewProject) -> Result<Project, StoreError> {
        let now = now_ms();
        let result = sqlx::query(
            "INSERT INTO projects (name, scm_type, scm_url, default_branch, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&input.name)
        .bind(input.scm_type.as_str())
        .bind(&input.scm_url)
        .bind(&input.default_branch)
        .bind(now)
        .bind(now)
        .execute(&self.pool)
        .await;

        let result = match result {
            Ok(result) => result,
            Err(e) if is_unique_violation(&e) => {
                return Err(StoreError::Unique(format!("项目名已存在：{}", input.name)));
            }
            Err(e) => return Err(e.into()),
        };
        let id = result.last_insert_rowid();
        Ok(Project {
            id,
            name: input.name,
            scm_type: input.scm_type,
            scm_url: input.scm_url,
            default_branch: input.default_branch,
            created_at: now,
            updated_at: now,
            pipeline_count: 0,
        })
    }

    /// 按名更新项目设置，并重新读取完整项目行（含 pipeline_count 与
    /// 数据库生成的 updated_at），保证 REST 响应不是写入前的快照。
    pub async fn update(
        &self,
        id: i64,
        name: &str,
        input: UpdateProject,
    ) -> Result<Project, StoreError> {
        let now = now_ms();
        match (input.scm_url, input.default_branch) {
            (Some(scm_url), Some(default_branch)) => {
                sqlx::query(
                    "UPDATE projects SET scm_url = ?, default_branch = ?, updated_at = MAX(updated_at + 1, ?)
                     WHERE id = ? AND lifecycle = 'active'",
                )
                .bind(scm_url)
                .bind(default_branch)
                .bind(now)
                .bind(id)
                .execute(&self.pool)
                .await?;
            }
            (Some(scm_url), None) => {
                sqlx::query(
                    "UPDATE projects SET scm_url = ?, updated_at = MAX(updated_at + 1, ?)
                     WHERE id = ? AND lifecycle = 'active'",
                )
                .bind(scm_url)
                .bind(now)
                .bind(id)
                .execute(&self.pool)
                .await?;
            }
            (None, Some(default_branch)) => {
                sqlx::query(
                    "UPDATE projects SET default_branch = ?, updated_at = MAX(updated_at + 1, ?)
                     WHERE id = ? AND lifecycle = 'active'",
                )
                .bind(default_branch)
                .bind(now)
                .bind(id)
                .execute(&self.pool)
                .await?;
            }
            (None, None) => {}
        }
        self.get_by_name(name)
            .await?
            .ok_or_else(|| StoreError::NotFound(format!("项目 {name} 不存在")))
    }

    /// 按名取项目；不存在返回 `None`。
    pub async fn get_by_name(&self, name: &str) -> Result<Option<Project>, StoreError> {
        let row =
            sqlx::query_as::<_, (i64, String, String, String, Option<String>, i64, i64, i64)>(
                "SELECT p.id, p.name, p.scm_type, p.scm_url, p.default_branch,
                    p.created_at, p.updated_at, COUNT(pl.id)
             FROM projects p
             LEFT JOIN pipelines pl ON pl.project_id = p.id
             WHERE p.name = ? AND p.lifecycle = 'active'
             GROUP BY p.id",
            )
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
        row.map(project_from_row).transpose()
    }

    /// 按行 id 取项目；不存在返回 `None`（engine 组装 SCM 上下文按
    /// builds.project_id 寻径）。
    pub async fn get_by_id(&self, id: i64) -> Result<Option<Project>, StoreError> {
        let row =
            sqlx::query_as::<_, (i64, String, String, String, Option<String>, i64, i64, i64)>(
                "SELECT p.id, p.name, p.scm_type, p.scm_url, p.default_branch,
                    p.created_at, p.updated_at, COUNT(pl.id)
             FROM projects p
             LEFT JOIN pipelines pl ON pl.project_id = p.id
             WHERE p.id = ? AND p.lifecycle = 'active'
             GROUP BY p.id",
            )
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.map(project_from_row).transpose()
    }
}

fn project_from_row(
    row: (i64, String, String, String, Option<String>, i64, i64, i64),
) -> Result<Project, StoreError> {
    Ok(Project {
        id: row.0,
        name: row.1,
        scm_type: ScmType::parse(&row.2)?,
        scm_url: row.3,
        default_branch: row.4,
        created_at: row.5,
        updated_at: row.6,
        pipeline_count: row.7,
    })
}
