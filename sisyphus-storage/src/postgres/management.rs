//! PostgreSQL project and administration data access. SQL and row decoding stay
//! in this adapter; callers use the same business models as the SQLite stores.

use sisyphus_model::{
    pipeline::{Pipeline, Revision},
    role::Role,
};
use sqlx::{PgPool, Row};

use crate::{
    artifacts::deletions::{DeletionJob, DeletionScope, DeletionState},
    database::{StoreError, now_ms},
    projects::{
        favorites::FavoriteRow,
        members::MemberRow,
        pipelines::{PipelineListItem, StoredPipeline},
        repository::{NewProject, Project, ScmType, UpdateProject},
        scm_credentials::ScmCredentialRow,
        secrets::SecretRow,
        triggers::{TriggerInput, TriggerKind, TriggerRow},
    },
    security::audit::{AuditEntry, AuditQuery},
    security::tokens::PatRow,
    smtp_config::{SmtpConfigRow, SmtpTls},
};

type AuditTuple = (i64, i64, String, String, Option<String>, Option<String>);

/// PostgreSQL implementations for project and administrative repositories.
#[derive(Debug, Clone)]
pub struct ManagementStore {
    pool: PgPool,
}

fn unique(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(|db| db.code().as_deref() == Some("23505"))
}

fn project(row: sqlx::postgres::PgRow) -> Result<Project, StoreError> {
    Ok(Project {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        scm_type: ScmType::parse(&row.try_get::<String, _>("scm_type")?)?,
        scm_url: row.try_get("scm_url")?,
        default_branch: row.try_get("default_branch")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        pipeline_count: row.try_get("pipeline_count")?,
    })
}

const PROJECT_COLUMNS: &str = "p.id, p.name, p.scm_type, p.scm_url, p.default_branch, p.created_at, p.updated_at, (SELECT COUNT(*) FROM pipelines pl WHERE pl.project_id = p.id) AS pipeline_count";

// The method names and return models mirror the documented SQLite repositories.
#[allow(missing_docs)]
impl ManagementStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Resolve a non-expired personal access token and its active owner.
    pub async fn find_valid_pat(
        &self,
        token_hash: &str,
        now: i64,
    ) -> Result<Option<crate::security::users::User>, StoreError> {
        let row = sqlx::query("SELECT u.id, u.username, u.password_hash, u.is_admin, u.disabled, u.created_at, u.updated_at FROM personal_access_tokens t JOIN users u ON u.id = t.user_id WHERE t.token_hash = $1 AND (t.expires_at IS NULL OR t.expires_at > $2)")
            .bind(token_hash).bind(now).fetch_optional(&self.pool).await?;
        row.map(user)
            .transpose()
            .map(|user| user.filter(|u| !u.disabled))
    }

    /// Insert a personal access token row.
    pub async fn insert_pat(
        &self,
        user_id: i64,
        name: &str,
        token_hash: &str,
        expires_at: Option<i64>,
        created_at: i64,
    ) -> Result<PatRow, StoreError> {
        let row = sqlx::query("INSERT INTO personal_access_tokens (user_id, name, token_hash, expires_at, created_at) VALUES ($1, $2, $3, $4, $5) RETURNING id, user_id, name, token_hash, expires_at, created_at")
            .bind(user_id).bind(name).bind(token_hash).bind(expires_at).bind(created_at).fetch_one(&self.pool).await?;
        Ok(PatRow {
            id: row.try_get("id")?,
            user_id: row.try_get("user_id")?,
            name: row.try_get("name")?,
            token_hash: row.try_get("token_hash")?,
            expires_at: row.try_get("expires_at")?,
            created_at: row.try_get("created_at")?,
        })
    }

    /// List a user's personal access tokens without exposing their values.
    pub async fn list_pats(&self, user_id: i64) -> Result<Vec<PatRow>, StoreError> {
        let rows = sqlx::query("SELECT id, user_id, name, token_hash, expires_at, created_at FROM personal_access_tokens WHERE user_id = $1 ORDER BY created_at, id")
            .bind(user_id).fetch_all(&self.pool).await?;
        rows.into_iter()
            .map(|row| {
                Ok(PatRow {
                    id: row.try_get("id")?,
                    user_id: row.try_get("user_id")?,
                    name: row.try_get("name")?,
                    token_hash: row.try_get("token_hash")?,
                    expires_at: row.try_get("expires_at")?,
                    created_at: row.try_get("created_at")?,
                })
            })
            .collect()
    }

    /// Find and revoke a token owned by a user.
    pub async fn revoke_pat(&self, user_id: i64, id: i64) -> Result<Option<PatRow>, StoreError> {
        let row = sqlx::query("DELETE FROM personal_access_tokens WHERE id = $1 AND user_id = $2 RETURNING id, user_id, name, token_hash, expires_at, created_at")
            .bind(id).bind(user_id).fetch_optional(&self.pool).await?;
        row.map(|row| {
            Ok(PatRow {
                id: row.try_get("id")?,
                user_id: row.try_get("user_id")?,
                name: row.try_get("name")?,
                token_hash: row.try_get("token_hash")?,
                expires_at: row.try_get("expires_at")?,
                created_at: row.try_get("created_at")?,
            })
        })
        .transpose()
    }

    /// Freeze a project and enqueue its asynchronous deletion.
    pub async fn enqueue_project_deletion(
        &self,
        project: &Project,
        requested_by: &str,
    ) -> Result<DeletionJob, StoreError> {
        let now = now_ms();
        let mut tx = self.pool.begin().await?;
        let changed = sqlx::query("UPDATE projects SET lifecycle = 'deleting', updated_at = GREATEST(updated_at + 1, $1) WHERE id = $2 AND lifecycle = 'active'")
            .bind(now).bind(project.id).execute(&mut *tx).await?.rows_affected();
        if changed == 0 {
            return Err(StoreError::Conflict(format!(
                "项目 {} 正在删除",
                project.name
            )));
        }
        let row = sqlx::query("INSERT INTO project_deletions (project_id, project_name, state, attempts, created_at, updated_at) VALUES ($1, $2, 'queued', 0, $3, $3) RETURNING id")
            .bind(project.id).bind(&project.name).bind(now).fetch_one(&mut *tx).await?;
        let id: i64 = row.try_get("id")?;
        self.audit(
            now,
            requested_by,
            "project_deletion_requested",
            Some(&project.name),
            Some(&serde_json::json!({"deletion_id":id}).to_string()),
        )
        .await?;
        tx.commit().await?;
        Ok(DeletionJob {
            id,
            project_id: project.id,
            project_name: project.name.clone(),
            scope: DeletionScope::Project,
            state: DeletionState::Queued,
            pipeline_name: None,
            build_number: None,
            set_id: None,
            attempts: 0,
            last_error: None,
            created_at: now,
            updated_at: now,
        })
    }

    /// List queued or completed project deletion jobs.
    pub async fn list_project_deletions(&self) -> Result<Vec<DeletionJob>, StoreError> {
        let rows = sqlx::query("SELECT id, project_id, project_name, state, attempts, last_error, created_at, updated_at FROM project_deletions ORDER BY created_at DESC, id DESC").fetch_all(&self.pool).await?;
        rows.into_iter().map(deletion_job).collect()
    }

    /// Requeue a failed project deletion.
    pub async fn retry_project_deletion(&self, id: i64) -> Result<Option<DeletionJob>, StoreError> {
        let now = now_ms();
        sqlx::query("UPDATE project_deletions SET state = 'queued', last_error = NULL, updated_at = $1 WHERE id = $2 AND state = 'failed'").bind(now).bind(id).execute(&self.pool).await?;
        let row = sqlx::query("SELECT id, project_id, project_name, state, attempts, last_error, created_at, updated_at FROM project_deletions WHERE id = $1").bind(id).fetch_optional(&self.pool).await?;
        row.map(deletion_job).transpose()
    }

    pub async fn audit(
        &self,
        ts: i64,
        actor: &str,
        event_type: &str,
        project_name: Option<&str>,
        detail: Option<&str>,
    ) -> Result<(), StoreError> {
        sqlx::query("INSERT INTO audit_log (ts, actor, event_type, project_name, detail) VALUES ($1, $2, $3, $4, $5)")
            .bind(ts).bind(actor).bind(event_type).bind(project_name).bind(detail).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn query_audit(
        &self,
        filter: &AuditQuery,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<AuditEntry>, StoreError> {
        let rows: Vec<AuditTuple> = sqlx::query_as(
            "SELECT id, ts, actor, event_type, project_name, detail FROM audit_log WHERE ($1::BIGINT IS NULL OR ts >= $1) AND ($2::BIGINT IS NULL OR ts <= $2) AND ($3::TEXT IS NULL OR actor = $3) AND ($4::TEXT IS NULL OR project_name = $4) AND ($5::TEXT IS NULL OR event_type = $5) ORDER BY ts DESC, id DESC LIMIT $6 OFFSET $7")
            .bind(filter.since).bind(filter.until).bind(filter.user.as_deref()).bind(filter.project.as_deref())
            .bind(filter.event.as_deref()).bind(limit).bind(offset).fetch_all(&self.pool).await?;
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

    pub async fn user_by_name(
        &self,
        username: &str,
    ) -> Result<Option<crate::security::users::User>, StoreError> {
        let row = sqlx::query("SELECT id, username, password_hash, is_admin, disabled, created_at, updated_at FROM users WHERE username = $1")
            .bind(username).fetch_optional(&self.pool).await?;
        row.map(|row| {
            Ok(crate::security::users::User {
                id: row.try_get("id")?,
                username: row.try_get("username")?,
                password_hash: row.try_get("password_hash")?,
                is_admin: row.try_get("is_admin")?,
                disabled: row.try_get("disabled")?,
                created_at: row.try_get("created_at")?,
                updated_at: row.try_get("updated_at")?,
            })
        })
        .transpose()
    }

    pub async fn list_projects(
        &self,
        is_admin: bool,
        user_id: i64,
        manageable: bool,
    ) -> Result<Vec<Project>, StoreError> {
        let sql = format!(
            "SELECT {PROJECT_COLUMNS} FROM projects p WHERE p.lifecycle = 'active' AND ($1 OR EXISTS (SELECT 1 FROM project_members m WHERE m.project_id = p.id AND m.user_id = $2 AND (NOT $3 OR m.role = 'admin'))) ORDER BY p.name"
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(is_admin)
            .bind(user_id)
            .bind(manageable)
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .map(project)
            .collect()
    }

    pub async fn get_project_by_name(&self, name: &str) -> Result<Option<Project>, StoreError> {
        let sql = format!(
            "SELECT {PROJECT_COLUMNS} FROM projects p WHERE p.name = $1 AND p.lifecycle = 'active'"
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(name)
            .fetch_optional(&self.pool)
            .await?
            .map(project)
            .transpose()
    }

    pub async fn list_users(&self) -> Result<Vec<crate::security::users::User>, StoreError> {
        let rows = sqlx::query("SELECT id, username, password_hash, is_admin, disabled, created_at, updated_at FROM users ORDER BY username")
            .fetch_all(&self.pool).await?;
        rows.into_iter().map(user).collect()
    }

    pub async fn list_user_directory(&self) -> Result<Vec<(i64, String)>, StoreError> {
        sqlx::query_as("SELECT id, username FROM users WHERE disabled = FALSE ORDER BY username")
            .fetch_all(&self.pool)
            .await
            .map_err(Into::into)
    }

    pub async fn create_user(
        &self,
        username: &str,
        password_hash: &str,
        is_admin: bool,
    ) -> Result<crate::security::users::User, StoreError> {
        let now = now_ms();
        let row = sqlx::query("INSERT INTO users (username, password_hash, is_admin, disabled, created_at, updated_at) VALUES ($1, $2, $3, FALSE, $4, $4) RETURNING id, username, password_hash, is_admin, disabled, created_at, updated_at")
            .bind(username).bind(password_hash).bind(is_admin).bind(now).fetch_one(&self.pool).await;
        match row {
            Ok(row) => user(row),
            Err(error) if unique(&error) => {
                Err(StoreError::Unique(format!("用户名已存在：{username}")))
            }
            Err(error) => Err(error.into()),
        }
    }

    pub async fn set_user_disabled(
        &self,
        id: i64,
        disabled: bool,
    ) -> Result<Option<crate::security::users::User>, StoreError> {
        let mut tx = self.pool.begin().await?;
        if disabled {
            // Lock active administrators to serialize competing disables.
            let admins: Vec<i64> = sqlx::query_scalar("SELECT id FROM users WHERE is_admin = TRUE AND disabled = FALSE ORDER BY id FOR UPDATE")
                .fetch_all(&mut *tx).await?;
            let target: Option<(bool, bool)> =
                sqlx::query_as("SELECT is_admin, disabled FROM users WHERE id = $1 FOR UPDATE")
                    .bind(id)
                    .fetch_optional(&mut *tx)
                    .await?;
            if target == Some((true, false)) && admins.len() <= 1 {
                return Err(StoreError::PreconditionFailed(
                    "不能禁用最后一位全局管理员".into(),
                ));
            }
        }
        let row = sqlx::query("UPDATE users SET disabled = $1, updated_at = GREATEST(updated_at + 1, $2) WHERE id = $3 RETURNING id, username, password_hash, is_admin, disabled, created_at, updated_at")
            .bind(disabled).bind(now_ms()).bind(id).fetch_optional(&mut *tx).await?;
        if disabled {
            sqlx::query("DELETE FROM sessions WHERE user_id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        row.map(user).transpose()
    }

    pub async fn set_user_password(
        &self,
        id: i64,
        password_hash: &str,
    ) -> Result<bool, StoreError> {
        Ok(sqlx::query("UPDATE users SET password_hash = $1, updated_at = GREATEST(updated_at + 1, $2) WHERE id = $3")
            .bind(password_hash).bind(now_ms()).bind(id).execute(&self.pool).await?.rows_affected() > 0)
    }

    pub async fn get_project_by_id(&self, id: i64) -> Result<Option<Project>, StoreError> {
        let sql = format!(
            "SELECT {PROJECT_COLUMNS} FROM projects p WHERE p.id = $1 AND p.lifecycle = 'active'"
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .map(project)
            .transpose()
    }

    pub async fn create_project(&self, input: NewProject) -> Result<Project, StoreError> {
        let now = now_ms();
        let result = sqlx::query("INSERT INTO projects (name, scm_type, scm_url, default_branch, created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $5) RETURNING id")
            .bind(&input.name).bind(input.scm_type.as_str()).bind(&input.scm_url).bind(&input.default_branch).bind(now)
            .fetch_one(&self.pool).await;
        let row = match result {
            Ok(row) => row,
            Err(error) if unique(&error) => {
                return Err(StoreError::Unique(format!("项目名已存在：{}", input.name)));
            }
            Err(error) => return Err(error.into()),
        };
        Ok(Project {
            id: row.try_get("id")?,
            name: input.name,
            scm_type: input.scm_type,
            scm_url: input.scm_url,
            default_branch: input.default_branch,
            created_at: now,
            updated_at: now,
            pipeline_count: 0,
        })
    }

    pub async fn update_project(
        &self,
        id: i64,
        name: &str,
        input: UpdateProject,
    ) -> Result<Project, StoreError> {
        if input.scm_url.is_none() && input.default_branch.is_none() {
            return self
                .get_project_by_name(name)
                .await?
                .ok_or_else(|| StoreError::NotFound(format!("项目 {name} 不存在")));
        }
        // The two booleans distinguish an omitted field from an explicit NULL.
        let (branch_set, branch) = match input.default_branch {
            Some(value) => (true, value),
            None => (false, None),
        };
        sqlx::query("UPDATE projects SET scm_url = CASE WHEN $1 THEN $2 ELSE scm_url END, default_branch = CASE WHEN $3 THEN $4 ELSE default_branch END, updated_at = GREATEST(updated_at + 1, $5) WHERE id = $6 AND lifecycle = 'active'")
            .bind(input.scm_url.is_some()).bind(input.scm_url).bind(branch_set).bind(branch).bind(now_ms()).bind(id)
            .execute(&self.pool).await?;
        self.get_project_by_name(name)
            .await?
            .ok_or_else(|| StoreError::NotFound(format!("项目 {name} 不存在")))
    }

    pub async fn list_pipelines(
        &self,
        is_admin: bool,
        user_id: i64,
    ) -> Result<Vec<PipelineListItem>, StoreError> {
        let rows: Vec<(String, String, i64)> = sqlx::query_as("SELECT j.name, p.name, p.updated_at FROM pipelines p JOIN projects j ON j.id = p.project_id WHERE j.lifecycle = 'active' AND ($1 OR EXISTS (SELECT 1 FROM project_members m WHERE m.project_id = j.id AND m.user_id = $2)) ORDER BY j.name, p.name")
            .bind(is_admin).bind(user_id).fetch_all(&self.pool).await?;
        Ok(rows
            .into_iter()
            .map(|(project, pipeline, updated_at)| PipelineListItem {
                project,
                pipeline,
                updated_at,
            })
            .collect())
    }

    pub async fn get_pipeline(
        &self,
        project: &str,
        name: &str,
    ) -> Result<Option<StoredPipeline>, StoreError> {
        let row: Option<(String, i64, String, i64, i64)> = sqlx::query_as("SELECT p.definition, p.revision, p.operator, p.created_at, p.updated_at FROM pipelines p JOIN projects j ON j.id = p.project_id WHERE j.name = $1 AND p.name = $2 AND j.lifecycle = 'active'")
            .bind(project).bind(name).fetch_optional(&self.pool).await?;
        row.map(|(definition, revision, operator, created_at, updated_at)| {
            Ok(StoredPipeline {
                definition,
                revision: u32::try_from(revision)
                    .map_err(|_| StoreError::InvalidStoredValue("pipeline revision".into()))?,
                operator,
                created_at,
                updated_at,
            })
        })
        .transpose()
    }

    pub async fn save_pipeline(
        &self,
        project: &str,
        name: &str,
        pipeline: &Pipeline,
        operator: &str,
    ) -> Result<Revision, StoreError> {
        if let Err(errors) = sisyphus_model::validate::validate(pipeline) {
            return Err(StoreError::InvalidDefinition(errors));
        }
        let definition = serde_json::to_string(pipeline).map_err(StoreError::DefinitionJson)?;
        let now = now_ms();
        // ON CONFLICT locks the existing row, so concurrent saves each receive a
        // distinct next revision without client-side read/modify/write retries.
        let revision: i64 = sqlx::query_scalar("INSERT INTO pipelines (project_id, name, definition, revision, operator, created_at, updated_at) SELECT id, $1, $2, 1, $3, $4, $4 FROM projects WHERE name = $5 AND lifecycle = 'active' ON CONFLICT (project_id, name) DO UPDATE SET definition = EXCLUDED.definition, revision = pipelines.revision + 1, operator = EXCLUDED.operator, updated_at = GREATEST(pipelines.updated_at + 1, EXCLUDED.updated_at) RETURNING revision")
            .bind(name).bind(definition).bind(operator).bind(now).bind(project).fetch_optional(&self.pool).await?
            .ok_or_else(|| StoreError::NotFound(format!("项目 {project} 不存在")))?;
        Ok(Revision {
            number: u32::try_from(revision)
                .map_err(|_| StoreError::InvalidStoredValue("pipeline revision".into()))?,
            operator: operator.into(),
            at_ms: now,
        })
    }

    pub async fn create_pipeline_if_absent(
        &self,
        project: &str,
        name: &str,
        pipeline: &Pipeline,
        operator: &str,
    ) -> Result<Revision, StoreError> {
        if let Err(errors) = sisyphus_model::validate::validate(pipeline) {
            return Err(StoreError::InvalidDefinition(errors));
        }
        let definition = serde_json::to_string(pipeline).map_err(StoreError::DefinitionJson)?;
        let now = now_ms();
        let inserted: Option<i64> = sqlx::query_scalar("INSERT INTO pipelines (project_id, name, definition, revision, operator, created_at, updated_at) SELECT id, $1, $2, 1, $3, $4, $4 FROM projects WHERE name = $5 AND lifecycle = 'active' ON CONFLICT (project_id, name) DO NOTHING RETURNING revision")
            .bind(name).bind(definition).bind(operator).bind(now).bind(project).fetch_optional(&self.pool).await?;
        if inserted.is_none() {
            if self.get_project_by_name(project).await?.is_none() {
                return Err(StoreError::NotFound(format!("项目 {project} 不存在")));
            }
            return Err(StoreError::PreconditionFailed(format!(
                "流水线 {project}/{name} 已存在"
            )));
        }
        Ok(Revision {
            number: 1,
            operator: operator.into(),
            at_ms: now,
        })
    }

    pub async fn role_of(&self, project_id: i64, user_id: i64) -> Result<Option<Role>, StoreError> {
        let role: Option<String> = sqlx::query_scalar(
            "SELECT role FROM project_members WHERE project_id = $1 AND user_id = $2",
        )
        .bind(project_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        role.map(|value| Role::parse(&value).map_err(StoreError::InvalidStoredValue))
            .transpose()
    }

    pub async fn list_members(&self, project_id: i64) -> Result<Vec<MemberRow>, StoreError> {
        let rows: Vec<(i64, String, String)> = sqlx::query_as("SELECT m.user_id, u.username, m.role FROM project_members m JOIN users u ON u.id = m.user_id WHERE m.project_id = $1 ORDER BY u.username")
            .bind(project_id).fetch_all(&self.pool).await?;
        rows.into_iter()
            .map(|(user_id, username, role)| {
                Ok(MemberRow {
                    user_id,
                    username,
                    role: Role::parse(&role).map_err(StoreError::InvalidStoredValue)?,
                })
            })
            .collect()
    }

    pub async fn replace_members(
        &self,
        project_id: i64,
        assignments: &[(i64, Role)],
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM project_members WHERE project_id = $1")
            .bind(project_id)
            .execute(&mut *tx)
            .await?;
        for (user_id, role) in assignments {
            sqlx::query(
                "INSERT INTO project_members (project_id, user_id, role) VALUES ($1, $2, $3)",
            )
            .bind(project_id)
            .bind(user_id)
            .bind(role.as_str())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn is_any_project_admin(&self, user_id: i64) -> Result<bool, StoreError> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM project_members WHERE user_id = $1 AND role = 'admin')",
        )
        .bind(user_id)
        .fetch_one(&self.pool)
        .await
        .map_err(Into::into)
    }

    pub async fn list_favorites(
        &self,
        user_id: i64,
        is_admin: bool,
    ) -> Result<Vec<FavoriteRow>, StoreError> {
        // Build history is introduced by #173. Favorites already persist here;
        // until that migration, their latest-build fields are empty.
        let rows: Vec<(String, String, i64)> = sqlx::query_as("SELECT p.name, f.pipeline_name, f.added_at FROM pipeline_favorites f JOIN projects p ON p.id = f.project_id WHERE f.user_id = $1 AND p.lifecycle = 'active' AND ($2 OR EXISTS (SELECT 1 FROM project_members m WHERE m.project_id = f.project_id AND m.user_id = $1)) ORDER BY f.added_at DESC, p.name, f.pipeline_name")
            .bind(user_id).bind(is_admin).fetch_all(&self.pool).await?;
        Ok(rows
            .into_iter()
            .map(|(project, pipeline, added_at)| FavoriteRow {
                project,
                pipeline,
                added_at,
                latest_number: None,
                latest_status: None,
                latest_started_at: None,
                latest_finished_at: None,
            })
            .collect())
    }

    pub async fn add_favorite(
        &self,
        user_id: i64,
        project_id: i64,
        pipeline_name: &str,
    ) -> Result<(), StoreError> {
        sqlx::query("INSERT INTO pipeline_favorites (user_id, project_id, pipeline_name, added_at) VALUES ($1, $2, $3, $4) ON CONFLICT (user_id, project_id, pipeline_name) DO NOTHING")
            .bind(user_id).bind(project_id).bind(pipeline_name).bind(now_ms()).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn remove_favorite(
        &self,
        user_id: i64,
        project_id: i64,
        pipeline_name: &str,
    ) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM pipeline_favorites WHERE user_id = $1 AND project_id = $2 AND pipeline_name = $3")
            .bind(user_id).bind(project_id).bind(pipeline_name).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn upsert_secret(
        &self,
        project_id: i64,
        name: &str,
        ciphertext: &[u8],
        updated_by: &str,
        now: i64,
    ) -> Result<SecretRow, StoreError> {
        let row = sqlx::query("INSERT INTO secrets (project_id, name, ciphertext, updated_by, created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $5) ON CONFLICT (project_id, name) DO UPDATE SET ciphertext = EXCLUDED.ciphertext, updated_by = EXCLUDED.updated_by, updated_at = EXCLUDED.updated_at RETURNING id, project_id, name, ciphertext, updated_by, created_at, updated_at")
            .bind(project_id).bind(name).bind(ciphertext).bind(updated_by).bind(now).fetch_one(&self.pool).await?;
        Ok(SecretRow {
            id: row.try_get("id")?,
            project_id: row.try_get("project_id")?,
            name: row.try_get("name")?,
            ciphertext: row.try_get("ciphertext")?,
            updated_by: row.try_get("updated_by")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }

    pub async fn list_secret_names(&self, project_id: i64) -> Result<Vec<String>, StoreError> {
        sqlx::query_scalar("SELECT name FROM secrets WHERE project_id = $1 ORDER BY name")
            .bind(project_id)
            .fetch_all(&self.pool)
            .await
            .map_err(Into::into)
    }

    pub async fn secret_exists(&self, project_id: i64, name: &str) -> Result<bool, StoreError> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM secrets WHERE project_id = $1 AND name = $2)",
        )
        .bind(project_id)
        .bind(name)
        .fetch_one(&self.pool)
        .await
        .map_err(Into::into)
    }

    pub async fn secret_ciphertexts(
        &self,
        project_id: i64,
        names: &[&str],
    ) -> Result<std::collections::HashMap<String, Vec<u8>>, StoreError> {
        if names.is_empty() {
            return Ok(Default::default());
        }
        let rows: Vec<(String, Vec<u8>)> = sqlx::query_as(
            "SELECT name, ciphertext FROM secrets WHERE project_id = $1 AND name = ANY($2)",
        )
        .bind(project_id)
        .bind(names)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    pub async fn delete_secret(&self, project_id: i64, name: &str) -> Result<bool, StoreError> {
        Ok(
            sqlx::query("DELETE FROM secrets WHERE project_id = $1 AND name = $2")
                .bind(project_id)
                .bind(name)
                .execute(&self.pool)
                .await?
                .rows_affected()
                > 0,
        )
    }

    pub async fn set_scm_credential(
        &self,
        project_id: i64,
        username: Option<&str>,
        ciphertext: Option<&[u8]>,
        updated_by: &str,
        now: i64,
    ) -> Result<(), StoreError> {
        if username.is_none() && ciphertext.is_none() {
            sqlx::query("DELETE FROM project_scm_credentials WHERE project_id = $1")
                .bind(project_id)
                .execute(&self.pool)
                .await?;
        } else {
            sqlx::query("INSERT INTO project_scm_credentials (project_id, username, password_ciphertext, updated_by, updated_at) VALUES ($1, $2, $3, $4, $5) ON CONFLICT (project_id) DO UPDATE SET username = EXCLUDED.username, password_ciphertext = EXCLUDED.password_ciphertext, updated_by = EXCLUDED.updated_by, updated_at = EXCLUDED.updated_at")
                .bind(project_id).bind(username).bind(ciphertext).bind(updated_by).bind(now).execute(&self.pool).await?;
        }
        Ok(())
    }

    pub async fn get_scm_credential(
        &self,
        project_id: i64,
    ) -> Result<Option<ScmCredentialRow>, StoreError> {
        let row = sqlx::query("SELECT project_id, username, password_ciphertext, updated_by, updated_at FROM project_scm_credentials WHERE project_id = $1")
            .bind(project_id).fetch_optional(&self.pool).await?;
        row.map(|row| {
            Ok(ScmCredentialRow {
                project_id: row.try_get("project_id")?,
                username: row.try_get("username")?,
                password_ciphertext: row.try_get("password_ciphertext")?,
                updated_by: row.try_get("updated_by")?,
                updated_at: row.try_get("updated_at")?,
            })
        })
        .transpose()
    }

    pub async fn get_smtp_config(&self) -> Result<Option<SmtpConfigRow>, StoreError> {
        let row = sqlx::query("SELECT host, port, username, password_ciphertext, tls, from_address, updated_by, updated_at FROM global_smtp_config WHERE id = 1")
            .fetch_optional(&self.pool).await?;
        row.map(|row| {
            let tls_value: String = row.try_get("tls")?;
            let tls = SmtpTls::parse(&tls_value)
                .ok_or_else(|| StoreError::InvalidStoredValue(format!("smtp tls: {tls_value}")))?;
            Ok(SmtpConfigRow {
                host: row.try_get("host")?,
                port: row.try_get("port")?,
                username: row.try_get("username")?,
                password_ciphertext: row.try_get("password_ciphertext")?,
                tls,
                from_address: row.try_get("from_address")?,
                updated_by: row.try_get("updated_by")?,
                updated_at: row.try_get("updated_at")?,
            })
        })
        .transpose()
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn set_smtp_config(
        &self,
        host: &str,
        port: i64,
        username: Option<&str>,
        ciphertext: Option<&[u8]>,
        tls: SmtpTls,
        from_address: &str,
        updated_by: &str,
        now: i64,
    ) -> Result<(), StoreError> {
        sqlx::query("INSERT INTO global_smtp_config (id, host, port, username, password_ciphertext, tls, from_address, updated_by, updated_at) VALUES (1, $1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT (id) DO UPDATE SET host = EXCLUDED.host, port = EXCLUDED.port, username = EXCLUDED.username, password_ciphertext = EXCLUDED.password_ciphertext, tls = EXCLUDED.tls, from_address = EXCLUDED.from_address, updated_by = EXCLUDED.updated_by, updated_at = EXCLUDED.updated_at")
            .bind(host).bind(port).bind(username).bind(ciphertext).bind(tls.as_str()).bind(from_address).bind(updated_by).bind(now)
            .execute(&self.pool).await?;
        Ok(())
    }

    pub async fn create_trigger(&self, input: TriggerInput) -> Result<TriggerRow, StoreError> {
        let now = now_ms();
        let row = sqlx::query("INSERT INTO triggers (project_id, pipeline_name, kind, spec, enabled, created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $6) RETURNING id")
            .bind(input.project_id).bind(&input.pipeline_name).bind(input.kind.as_str()).bind(&input.spec).bind(input.enabled).bind(now)
            .fetch_one(&self.pool).await;
        let row = match row {
            Ok(row) => row,
            Err(error) if unique(&error) => {
                return Err(StoreError::Unique(format!(
                    "触发器已存在：{}:{}",
                    input.pipeline_name,
                    input.kind.as_str()
                )));
            }
            Err(error) => return Err(error.into()),
        };
        self.get_trigger(row.try_get("id")?)
            .await?
            .ok_or_else(|| StoreError::NotFound("刚创建的触发器不存在".into()))
    }

    pub async fn update_trigger(
        &self,
        id: i64,
        spec: Option<&str>,
        enabled: Option<bool>,
    ) -> Result<bool, StoreError> {
        Ok(sqlx::query("UPDATE triggers SET spec = COALESCE($1, spec), enabled = COALESCE($2, enabled), updated_at = $3 WHERE id = $4")
            .bind(spec).bind(enabled).bind(now_ms()).bind(id).execute(&self.pool).await?.rows_affected() > 0)
    }

    pub async fn record_trigger_baseline(
        &self,
        id: i64,
        commit: &str,
        probed_at: i64,
    ) -> Result<bool, StoreError> {
        Ok(sqlx::query("UPDATE triggers SET baseline_commit = $1, last_probe_at = $2, last_probe_error = NULL, updated_at = $3 WHERE id = $4")
            .bind(commit).bind(probed_at).bind(now_ms()).bind(id).execute(&self.pool).await?.rows_affected() > 0)
    }

    pub async fn record_trigger_probe(
        &self,
        id: i64,
        probed_at: i64,
        error: Option<&str>,
    ) -> Result<bool, StoreError> {
        Ok(sqlx::query("UPDATE triggers SET last_probe_at = $1, last_probe_error = $2, updated_at = $3 WHERE id = $4")
            .bind(probed_at).bind(error).bind(now_ms()).bind(id).execute(&self.pool).await?.rows_affected() > 0)
    }

    pub async fn reset_trigger_baseline(&self, id: i64) -> Result<bool, StoreError> {
        Ok(sqlx::query("UPDATE triggers SET baseline_commit = NULL, last_probe_at = NULL, last_probe_error = NULL, updated_at = $1 WHERE id = $2")
            .bind(now_ms()).bind(id).execute(&self.pool).await?.rows_affected() > 0)
    }

    pub async fn list_pipeline_triggers(
        &self,
        project_id: i64,
        pipeline_name: &str,
    ) -> Result<Vec<TriggerRow>, StoreError> {
        sqlx::query("SELECT id, project_id, pipeline_name, kind, spec, enabled, baseline_commit, last_probe_at, last_probe_error, created_at, updated_at FROM triggers WHERE project_id = $1 AND pipeline_name = $2 ORDER BY kind")
            .bind(project_id).bind(pipeline_name).fetch_all(&self.pool).await?.into_iter().map(trigger).collect()
    }

    pub async fn list_enabled_triggers(&self) -> Result<Vec<TriggerRow>, StoreError> {
        sqlx::query("SELECT id, project_id, pipeline_name, kind, spec, enabled, baseline_commit, last_probe_at, last_probe_error, created_at, updated_at FROM triggers WHERE enabled = TRUE ORDER BY id")
            .fetch_all(&self.pool).await?.into_iter().map(trigger).collect()
    }

    pub async fn get_trigger(&self, id: i64) -> Result<Option<TriggerRow>, StoreError> {
        sqlx::query("SELECT id, project_id, pipeline_name, kind, spec, enabled, baseline_commit, last_probe_at, last_probe_error, created_at, updated_at FROM triggers WHERE id = $1")
            .bind(id).fetch_optional(&self.pool).await?.map(trigger).transpose()
    }

    pub async fn get_trigger_by_key(
        &self,
        project_id: i64,
        pipeline_name: &str,
        kind: TriggerKind,
    ) -> Result<Option<TriggerRow>, StoreError> {
        sqlx::query("SELECT id, project_id, pipeline_name, kind, spec, enabled, baseline_commit, last_probe_at, last_probe_error, created_at, updated_at FROM triggers WHERE project_id = $1 AND pipeline_name = $2 AND kind = $3")
            .bind(project_id).bind(pipeline_name).bind(kind.as_str()).fetch_optional(&self.pool).await?.map(trigger).transpose()
    }
}

fn trigger(row: sqlx::postgres::PgRow) -> Result<TriggerRow, StoreError> {
    Ok(TriggerRow {
        id: row.try_get("id")?,
        project_id: row.try_get("project_id")?,
        pipeline_name: row.try_get("pipeline_name")?,
        kind: TriggerKind::parse(&row.try_get::<String, _>("kind")?)?,
        spec: row.try_get("spec")?,
        enabled: row.try_get("enabled")?,
        baseline_commit: row.try_get("baseline_commit")?,
        last_probe_at: row.try_get("last_probe_at")?,
        last_probe_error: row.try_get("last_probe_error")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn user(row: sqlx::postgres::PgRow) -> Result<crate::security::users::User, StoreError> {
    Ok(crate::security::users::User {
        id: row.try_get("id")?,
        username: row.try_get("username")?,
        password_hash: row.try_get("password_hash")?,
        is_admin: row.try_get("is_admin")?,
        disabled: row.try_get("disabled")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn deletion_job(row: sqlx::postgres::PgRow) -> Result<DeletionJob, StoreError> {
    let state = match row.try_get::<String, _>("state")?.as_str() {
        "queued" => DeletionState::Queued,
        "running" => DeletionState::Running,
        "failed" => DeletionState::Failed,
        "completed" => DeletionState::Completed,
        value => {
            return Err(StoreError::InvalidStoredValue(format!(
                "deletion state: {value}"
            )));
        }
    };
    Ok(DeletionJob {
        id: row.try_get("id")?,
        project_id: row.try_get("project_id")?,
        project_name: row.try_get("project_name")?,
        scope: DeletionScope::Project,
        state,
        pipeline_name: None,
        build_number: None,
        set_id: None,
        attempts: row.try_get("attempts")?,
        last_error: row.try_get("last_error")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}
