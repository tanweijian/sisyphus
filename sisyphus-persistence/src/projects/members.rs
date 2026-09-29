//! SQLite project membership and role repository.

use super::StoreError;
use sisyphus_model::role::Role;
pub use sisyphus_storage::projects::members::MemberRow;
use sqlx::SqlitePool;

fn invalid_role(message: String) -> StoreError {
    StoreError::Db(sqlx::Error::ColumnDecode {
        index: "role".into(),
        source: message.into(),
    })
}

/// SQLite project membership and role repository.
#[derive(Debug, Clone)]
pub struct MemberRepo {
    pool: SqlitePool,
}

impl MemberRepo {
    /// 以连接池构造。
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 用户在某项目的角色；未分配返回 `None`（授权层裁决 404/403）。
    pub async fn role_of(&self, project_id: i64, user_id: i64) -> Result<Option<Role>, StoreError> {
        let row = sqlx::query_scalar::<_, String>(
            "SELECT role FROM project_members WHERE project_id = ? AND user_id = ?",
        )
        .bind(project_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|s| Role::parse(&s).map_err(invalid_role))
            .transpose()
    }

    /// 项目成员清单（联用户名，按用户名排序输出稳定）。
    pub async fn list_by_project(&self, project_id: i64) -> Result<Vec<MemberRow>, StoreError> {
        let rows = sqlx::query_as::<_, (i64, String, String)>(
            "SELECT m.user_id, u.username, m.role
                 FROM project_members m JOIN users u ON u.id = m.user_id
                 WHERE m.project_id = ?
                 ORDER BY u.username",
        )
        .bind(project_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(user_id, username, role)| {
                Ok(MemberRow {
                    user_id,
                    username,
                    role: Role::parse(&role).map_err(invalid_role)?,
                })
            })
            .collect()
    }

    /// 整组替换项目成员（PUT 语义）：事务内删全部旧行再插入提交清单，
    /// 中途失败整体回滚（不出现半套成员）。用户存在性由调用侧先行校验
    /// （repo 只管落库语义，引用完整性由外键兜底）。
    pub async fn replace_all(
        &self,
        project_id: i64,
        assignments: &[(i64, Role)],
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM project_members WHERE project_id = ?")
            .bind(project_id)
            .execute(&mut *tx)
            .await?;
        for (user_id, role) in assignments {
            sqlx::query("INSERT INTO project_members (project_id, user_id, role) VALUES (?, ?, ?)")
                .bind(project_id)
                .bind(user_id)
                .bind(role.as_str())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// 用户是否为任意项目的 admin（用户目录端点的守卫：项目 admin 即可读
    /// 最小目录，全局 admin 由调用侧先行放行）。
    pub async fn is_any_project_admin(&self, user_id: i64) -> Result<bool, StoreError> {
        let hit: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM project_members WHERE user_id = ? AND role = 'admin' LIMIT 1",
        )
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(hit.is_some())
    }
}
