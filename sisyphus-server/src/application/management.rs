//! 项目管理、权限、收藏、机密、SCM 与项目删除应用能力。
//!
//! HTTP adapter 只负责 DTO、认证上下文和协议错误映射；SQLite/PostgreSQL
//! dispatch、业务校验、加密、审计与异步删除编排统一收口在这里。

use std::{path::PathBuf, sync::Arc};

use sisyphus_model::role::{Permission, Role};
use sisyphus_store::{
    PostgresStore, SqliteStore,
    database::{StoreError, now_ms},
    projects::{
        favorites::FavoriteRow,
        members::MemberRow,
        repository::{NewProject, Project, ScmType, UpdateProject},
        scm_credentials::ScmCredentialRow,
    },
    security::audit::AuditEvent,
};

use crate::{
    scm::PlainScmCred,
    security::{MasterKey, ensure_master_key},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ValidationIssue {
    pub path: String,
    pub message: String,
}

#[derive(Debug)]
pub(crate) enum Error {
    Validation(Vec<ValidationIssue>),
    NotFound(String),
    Forbidden(String),
    Conflict(String),
    Storage,
    Encryption,
}

fn store_error(error: StoreError) -> Error {
    match error {
        StoreError::Unique(message) | StoreError::Conflict(message) => Error::Conflict(message),
        StoreError::NotFound(message) => Error::NotFound(message),
        other => {
            tracing::error!(error = %other, "项目管理应用持久化失败");
            Error::Storage
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CreateProjectInput {
    pub name: String,
    pub scm_type: ScmType,
    pub scm_url: String,
    pub default_branch: Option<String>,
    pub scm_username: Option<String>,
    pub scm_password: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct UpdateProjectInput {
    pub scm_url: Option<String>,
    pub default_branch: Option<Option<String>>,
}

#[derive(Debug, Clone)]
pub(crate) struct ProjectAccess {
    pub project: Project,
    pub role: Role,
}

#[derive(Debug, Clone)]
pub(crate) struct MemberAssignment {
    pub username: String,
    pub role: Role,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeletionScope {
    Set,
    Build,
    Project,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeletionState {
    Queued,
    Running,
    Failed,
    Completed,
}

#[derive(Debug, Clone)]
pub(crate) struct DeletionJob {
    pub id: i64,
    pub project_id: i64,
    pub project_name: String,
    pub scope: DeletionScope,
    pub state: DeletionState,
    pub pipeline_name: Option<String>,
    pub build_number: Option<i64>,
    pub set_id: Option<i64>,
    pub attempts: i64,
    pub last_error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<sisyphus_store::artifacts::deletions::DeletionJob> for DeletionJob {
    fn from(row: sisyphus_store::artifacts::deletions::DeletionJob) -> Self {
        use sisyphus_store::artifacts::deletions::{
            DeletionScope as StoreDeletionScope, DeletionState as StoreDeletionState,
        };
        Self {
            id: row.id,
            project_id: row.project_id,
            project_name: row.project_name,
            scope: match row.scope {
                StoreDeletionScope::Set => DeletionScope::Set,
                StoreDeletionScope::Build => DeletionScope::Build,
                StoreDeletionScope::Project => DeletionScope::Project,
            },
            state: match row.state {
                StoreDeletionState::Queued => DeletionState::Queued,
                StoreDeletionState::Running => DeletionState::Running,
                StoreDeletionState::Failed => DeletionState::Failed,
                StoreDeletionState::Completed => DeletionState::Completed,
            },
            pipeline_name: row.pipeline_name,
            build_number: row.build_number,
            set_id: row.set_id,
            attempts: row.attempts,
            last_error: row.last_error,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

impl From<sisyphus_store::artifacts::postgres_deletions::DeletionJob> for DeletionJob {
    fn from(row: sisyphus_store::artifacts::postgres_deletions::DeletionJob) -> Self {
        use sisyphus_store::artifacts::postgres_deletions::{
            DeletionScope as StoreDeletionScope, DeletionState as StoreDeletionState,
        };
        Self {
            id: row.id,
            project_id: row.project_id,
            project_name: row.project_name,
            scope: match row.scope {
                StoreDeletionScope::Set => DeletionScope::Set,
                StoreDeletionScope::Build => DeletionScope::Build,
                StoreDeletionScope::Project => DeletionScope::Project,
            },
            state: match row.state {
                StoreDeletionState::Queued => DeletionState::Queued,
                StoreDeletionState::Running => DeletionState::Running,
                StoreDeletionState::Failed => DeletionState::Failed,
                StoreDeletionState::Completed => DeletionState::Completed,
            },
            pipeline_name: row.pipeline_name,
            build_number: row.build_number,
            set_id: row.set_id,
            attempts: row.attempts,
            last_error: row.last_error,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

#[derive(Clone)]
enum Backend {
    Sqlite(SqliteStore),
    Postgres(Arc<tokio::sync::RwLock<Option<PostgresStore>>>),
}

#[derive(Clone)]
enum MasterKeySource {
    Ready(MasterKey),
    Path(PathBuf),
}

#[derive(Clone)]
/// 后端中立的项目管理应用能力。
pub struct Application {
    backend: Backend,
    master_key: MasterKeySource,
}

impl std::fmt::Debug for Application {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManagementApplication")
            .field(
                "backend",
                &match self.backend {
                    Backend::Sqlite(_) => "sqlite",
                    Backend::Postgres(_) => "postgresql",
                },
            )
            .finish_non_exhaustive()
    }
}

impl Application {
    pub(crate) fn sqlite(store: SqliteStore, master_key: MasterKey) -> Self {
        Self {
            backend: Backend::Sqlite(store),
            master_key: MasterKeySource::Ready(master_key),
        }
    }

    pub(crate) fn postgres(
        store: Arc<tokio::sync::RwLock<Option<PostgresStore>>>,
        master_key_path: PathBuf,
    ) -> Self {
        Self {
            backend: Backend::Postgres(store),
            master_key: MasterKeySource::Path(master_key_path),
        }
    }

    async fn postgres_store(&self) -> Result<PostgresStore, Error> {
        let Backend::Postgres(store) = &self.backend else {
            unreachable!("postgres adapter requested for sqlite application")
        };
        store.read().await.clone().ok_or(Error::Storage)
    }

    fn master_key(&self) -> Result<MasterKey, Error> {
        match &self.master_key {
            MasterKeySource::Ready(key) => Ok(*key),
            MasterKeySource::Path(path) => ensure_master_key(path).map_err(|error| {
                tracing::error!(%error, "项目管理应用读取主密钥失败");
                Error::Encryption
            }),
        }
    }

    async fn audit(
        &self,
        actor: &str,
        event: AuditEvent,
        project: Option<&str>,
        detail: Option<&str>,
    ) -> Result<(), Error> {
        match &self.backend {
            Backend::Sqlite(store) => store
                .audit()
                .insert(now_ms(), actor, event, project, detail)
                .await
                .map(|_| ())
                .map_err(store_error),
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .identity()
                .audit(now_ms(), actor, event.as_str(), project, detail)
                .await
                .map_err(store_error),
        }
    }

    pub(crate) async fn authorize(
        &self,
        name: &str,
        user_id: i64,
        is_admin: bool,
        permission: Permission,
    ) -> Result<ProjectAccess, Error> {
        let project = match &self.backend {
            Backend::Sqlite(store) => store
                .projects()
                .get_by_name(name)
                .await
                .map_err(store_error)?,
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .business_management()
                .get_project_by_name(name)
                .await
                .map_err(store_error)?,
        }
        .ok_or_else(|| Error::NotFound(format!("项目 {name} 不存在")))?;
        let role = if is_admin {
            Role::Admin
        } else {
            match &self.backend {
                Backend::Sqlite(store) => store
                    .members()
                    .role_of(project.id, user_id)
                    .await
                    .map_err(store_error)?,
                Backend::Postgres(_) => self
                    .postgres_store()
                    .await?
                    .business_management()
                    .role_of(project.id, user_id)
                    .await
                    .map_err(store_error)?,
            }
            .ok_or_else(|| Error::NotFound(format!("项目 {name} 不存在")))?
        };
        if !role.satisfies(permission) {
            return Err(Error::Forbidden(format!(
                "项目 {name} 权限不足：{} 需要 {} 及以上档位",
                permission_label(permission),
                permission.min_role().as_str()
            )));
        }
        Ok(ProjectAccess { project, role })
    }

    pub(crate) async fn list_projects(
        &self,
        user_id: i64,
        is_admin: bool,
        manageable: bool,
    ) -> Result<Vec<Project>, Error> {
        match &self.backend {
            Backend::Sqlite(store) if manageable => store
                .projects()
                .list_manageable(is_admin, user_id)
                .await
                .map_err(store_error),
            Backend::Sqlite(store) => store
                .projects()
                .list_visible(is_admin, user_id)
                .await
                .map_err(store_error),
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .business_management()
                .list_projects(is_admin, user_id, manageable)
                .await
                .map_err(store_error),
        }
    }

    pub(crate) async fn create_project(
        &self,
        actor: &str,
        input: CreateProjectInput,
    ) -> Result<Project, Error> {
        let issues = validate_create(&input);
        if !issues.is_empty() {
            return Err(Error::Validation(issues));
        }
        let scm_username = input
            .scm_username
            .as_ref()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        let scm_password = input.scm_password.filter(|value| !value.is_empty());
        let new_project = NewProject {
            name: input.name.trim().to_owned(),
            scm_type: input.scm_type,
            scm_url: input.scm_url.trim().to_owned(),
            default_branch: input
                .default_branch
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty()),
        };
        let project = match &self.backend {
            Backend::Sqlite(store) => store
                .projects()
                .create(new_project)
                .await
                .map_err(store_error)?,
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .business_management()
                .create_project(new_project)
                .await
                .map_err(store_error)?,
        };
        self.audit(actor, AuditEvent::ProjectCreated, Some(&project.name), None)
            .await?;
        let ciphertext = scm_password
            .as_deref()
            .map(|password| {
                crate::security::encrypt(&self.master_key()?, password.as_bytes())
                    .map_err(|_| Error::Encryption)
            })
            .transpose()?;
        if scm_username.is_some() || ciphertext.is_some() {
            self.set_scm_row(
                project.id,
                scm_username.as_deref(),
                ciphertext.as_deref(),
                actor,
            )
            .await?;
            self.audit(
                actor,
                AuditEvent::ScmCredentialSet,
                Some(&project.name),
                Some(r#"{"action":"set"}"#),
            )
            .await?;
        }
        Ok(project)
    }

    pub(crate) async fn update_project(
        &self,
        project: &Project,
        input: UpdateProjectInput,
    ) -> Result<Project, Error> {
        let issues = validate_update(project, &input);
        if !issues.is_empty() {
            return Err(Error::Validation(issues));
        }
        let update = UpdateProject {
            scm_url: input.scm_url.map(|value| value.trim().to_owned()),
            default_branch: input.default_branch.map(|branch| {
                branch
                    .map(|value| value.trim().to_owned())
                    .filter(|value| !value.is_empty())
            }),
        };
        match &self.backend {
            Backend::Sqlite(store) => store
                .projects()
                .update(project.id, &project.name, update)
                .await
                .map_err(store_error),
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .business_management()
                .update_project(project.id, &project.name, update)
                .await
                .map_err(store_error),
        }
    }

    pub(crate) async fn delete_project(
        &self,
        name: &str,
        actor: &str,
    ) -> Result<DeletionJob, Error> {
        let project = self
            .project_by_name(name)
            .await?
            .ok_or_else(|| Error::NotFound(format!("项目 {name} 不存在")))?;
        let job: DeletionJob = match &self.backend {
            Backend::Sqlite(store) => store
                .deletions()
                .enqueue_project(project.id, actor)
                .await
                .map_err(store_error)?
                .into(),
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .deletions()
                .enqueue_project(project.id, actor)
                .await
                .map_err(store_error)?
                .into(),
        };
        let detail = serde_json::json!({ "deletion_id": job.id }).to_string();
        self.audit(
            actor,
            AuditEvent::ProjectDeletionRequested,
            Some(name),
            Some(&detail),
        )
        .await?;
        Ok(job)
    }

    pub(crate) async fn list_project_deletions(&self) -> Result<Vec<DeletionJob>, Error> {
        match &self.backend {
            Backend::Sqlite(store) => store
                .deletions()
                .list_project_deletions()
                .await
                .map(|rows| rows.into_iter().map(Into::into).collect())
                .map_err(store_error),
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .deletions()
                .list_project_deletions()
                .await
                .map(|rows| rows.into_iter().map(Into::into).collect())
                .map_err(store_error),
        }
    }

    pub(crate) async fn retry_project_deletion(&self, id: i64) -> Result<DeletionJob, Error> {
        let job = match &self.backend {
            Backend::Sqlite(store) => store
                .deletions()
                .retry_project(id)
                .await
                .map_err(store_error)?
                .map(Into::into),
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .deletions()
                .retry_project(id)
                .await
                .map_err(store_error)?
                .map(Into::into),
        };
        job.ok_or_else(|| Error::NotFound("项目删除任务不存在".into()))
    }

    pub(crate) async fn list_members(&self, project_id: i64) -> Result<Vec<MemberRow>, Error> {
        match &self.backend {
            Backend::Sqlite(store) => store
                .members()
                .list_by_project(project_id)
                .await
                .map_err(store_error),
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .business_management()
                .list_members(project_id)
                .await
                .map_err(store_error),
        }
    }

    pub(crate) async fn replace_members(
        &self,
        project: &Project,
        actor: &str,
        assignments: Vec<MemberAssignment>,
    ) -> Result<Vec<MemberRow>, Error> {
        let mut issues = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut resolved = Vec::with_capacity(assignments.len());
        for (index, assignment) in assignments.iter().enumerate() {
            let username = assignment.username.trim();
            if username.is_empty() {
                issues.push(ValidationIssue {
                    path: format!("members[{index}].username"),
                    message: "用户名不能为空".into(),
                });
            } else if !seen.insert(username.to_owned()) {
                issues.push(ValidationIssue {
                    path: format!("members[{index}].username"),
                    message: format!("成员清单中用户名重复：{username}"),
                });
            }
        }
        for (index, assignment) in assignments.iter().enumerate() {
            let username = assignment.username.trim();
            if username.is_empty() {
                continue;
            }
            if let Some(user_id) = self.user_id_by_name(username).await? {
                resolved.push((user_id, assignment.role));
            } else {
                issues.push(ValidationIssue {
                    path: format!("members[{index}].username"),
                    message: format!("用户不存在：{username}"),
                });
            }
        }
        if !issues.is_empty() {
            return Err(Error::Validation(issues));
        }
        match &self.backend {
            Backend::Sqlite(store) => store
                .members()
                .replace_all(project.id, &resolved)
                .await
                .map_err(store_error)?,
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .business_management()
                .replace_members(project.id, &resolved)
                .await
                .map_err(store_error)?,
        }
        let rows = self.list_members(project.id).await?;
        let detail = serde_json::json!({
            "members": rows.iter().map(|row| {
                serde_json::json!({ "username": row.username, "role": row.role.as_str() })
            }).collect::<Vec<_>>()
        })
        .to_string();
        self.audit(
            actor,
            AuditEvent::MemberRolesChanged,
            Some(&project.name),
            Some(&detail),
        )
        .await?;
        Ok(rows)
    }

    pub(crate) async fn list_favorites(
        &self,
        user_id: i64,
        is_admin: bool,
    ) -> Result<Vec<FavoriteRow>, Error> {
        match &self.backend {
            Backend::Sqlite(store) => store
                .favorites()
                .list_by_user(user_id, is_admin)
                .await
                .map_err(store_error),
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .business_management()
                .list_favorites(user_id, is_admin)
                .await
                .map_err(store_error),
        }
    }

    pub(crate) async fn set_favorite(
        &self,
        user_id: i64,
        project: &Project,
        pipeline: &str,
        favorite: bool,
    ) -> Result<(), Error> {
        if !self.pipeline_exists(&project.name, pipeline).await? {
            return Err(Error::NotFound("流水线不存在".into()));
        }
        match (&self.backend, favorite) {
            (Backend::Sqlite(store), true) => store
                .favorites()
                .add(user_id, project.id, pipeline)
                .await
                .map_err(store_error),
            (Backend::Sqlite(store), false) => store
                .favorites()
                .remove(user_id, project.id, pipeline)
                .await
                .map_err(store_error),
            (Backend::Postgres(_), true) => self
                .postgres_store()
                .await?
                .business_management()
                .add_favorite(user_id, project.id, pipeline)
                .await
                .map_err(store_error),
            (Backend::Postgres(_), false) => self
                .postgres_store()
                .await?
                .business_management()
                .remove_favorite(user_id, project.id, pipeline)
                .await
                .map_err(store_error),
        }
    }

    pub(crate) async fn list_secret_names(&self, project_id: i64) -> Result<Vec<String>, Error> {
        match &self.backend {
            Backend::Sqlite(store) => store
                .secrets()
                .list_names(project_id)
                .await
                .map_err(store_error),
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .business_management()
                .list_secret_names(project_id)
                .await
                .map_err(store_error),
        }
    }

    pub(crate) async fn put_secret(
        &self,
        project: &Project,
        name: &str,
        value: &str,
        actor: &str,
    ) -> Result<(), Error> {
        validate_secret_name(name)?;
        let existed = match &self.backend {
            Backend::Sqlite(store) => store
                .secrets()
                .exists(project.id, name)
                .await
                .map_err(store_error)?,
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .business_management()
                .secret_exists(project.id, name)
                .await
                .map_err(store_error)?,
        };
        let ciphertext = crate::security::encrypt(&self.master_key()?, value.as_bytes())
            .map_err(|_| Error::Encryption)?;
        match &self.backend {
            Backend::Sqlite(store) => store
                .secrets()
                .upsert(project.id, name, &ciphertext, actor, now_ms())
                .await
                .map(|_| ())
                .map_err(store_error)?,
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .business_management()
                .upsert_secret(project.id, name, &ciphertext, actor, now_ms())
                .await
                .map(|_| ())
                .map_err(store_error)?,
        }
        let detail = serde_json::json!({ "secret": name }).to_string();
        self.audit(
            actor,
            if existed {
                AuditEvent::SecretOverwritten
            } else {
                AuditEvent::SecretCreated
            },
            Some(&project.name),
            Some(&detail),
        )
        .await
    }

    pub(crate) async fn delete_secret(
        &self,
        project: &Project,
        name: &str,
        actor: &str,
    ) -> Result<(), Error> {
        validate_secret_name(name)?;
        let deleted = match &self.backend {
            Backend::Sqlite(store) => store
                .secrets()
                .delete(project.id, name)
                .await
                .map_err(store_error)?,
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .business_management()
                .delete_secret(project.id, name)
                .await
                .map_err(store_error)?,
        };
        if !deleted {
            return Err(Error::NotFound(format!("机密不存在：{name}")));
        }
        let detail = serde_json::json!({ "secret": name }).to_string();
        self.audit(
            actor,
            AuditEvent::SecretDeleted,
            Some(&project.name),
            Some(&detail),
        )
        .await
    }

    pub(crate) async fn put_scm_credential(
        &self,
        project: &Project,
        username: Option<String>,
        password: Option<String>,
        actor: &str,
    ) -> Result<(), Error> {
        let username = username.filter(|value| !value.is_empty());
        let ciphertext = password
            .as_deref()
            .filter(|value| !value.is_empty())
            .map(|password| {
                crate::security::encrypt(&self.master_key()?, password.as_bytes())
                    .map_err(|_| Error::Encryption)
            })
            .transpose()?;
        self.set_scm_row(
            project.id,
            username.as_deref(),
            ciphertext.as_deref(),
            actor,
        )
        .await?;
        let action = if username.is_none() && ciphertext.is_none() {
            "clear"
        } else {
            "set"
        };
        let detail = serde_json::json!({ "action": action }).to_string();
        self.audit(
            actor,
            AuditEvent::ScmCredentialSet,
            Some(&project.name),
            Some(&detail),
        )
        .await
    }

    pub(crate) async fn scm_credential(
        &self,
        project_id: i64,
    ) -> Result<Option<PlainScmCred>, Error> {
        let row: Option<ScmCredentialRow> = match &self.backend {
            Backend::Sqlite(store) => store
                .scm_credentials()
                .get(project_id)
                .await
                .map_err(store_error)?,
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .business_management()
                .get_scm_credential(project_id)
                .await
                .map_err(store_error)?,
        };
        crate::scm::resolve_plain_cred(row, &self.master_key()?).map_err(|error| {
            tracing::error!(%error, "SCM 凭据解密失败");
            Error::Encryption
        })
    }

    async fn project_by_name(&self, name: &str) -> Result<Option<Project>, Error> {
        match &self.backend {
            Backend::Sqlite(store) => store
                .projects()
                .get_by_name(name)
                .await
                .map_err(store_error),
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .business_management()
                .get_project_by_name(name)
                .await
                .map_err(store_error),
        }
    }

    async fn user_id_by_name(&self, name: &str) -> Result<Option<i64>, Error> {
        match &self.backend {
            Backend::Sqlite(store) => store
                .users()
                .get_by_username(name)
                .await
                .map(|user| user.map(|user| user.id))
                .map_err(store_error),
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .identity()
                .user_by_name(name)
                .await
                .map(|user| user.map(|user| user.id))
                .map_err(store_error),
        }
    }

    async fn pipeline_exists(&self, project: &str, pipeline: &str) -> Result<bool, Error> {
        match &self.backend {
            Backend::Sqlite(store) => store
                .pipelines()
                .get(project, pipeline)
                .await
                .map(|row| row.is_some())
                .map_err(store_error),
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .business_management()
                .get_pipeline(project, pipeline)
                .await
                .map(|row| row.is_some())
                .map_err(store_error),
        }
    }

    async fn set_scm_row(
        &self,
        project_id: i64,
        username: Option<&str>,
        ciphertext: Option<&[u8]>,
        actor: &str,
    ) -> Result<(), Error> {
        match &self.backend {
            Backend::Sqlite(store) => store
                .scm_credentials()
                .set(project_id, username, ciphertext, actor, now_ms())
                .await
                .map_err(store_error),
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .business_management()
                .set_scm_credential(project_id, username, ciphertext, actor, now_ms())
                .await
                .map_err(store_error),
        }
    }
}

pub(crate) fn validate_create(input: &CreateProjectInput) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    if input.name.trim().is_empty() {
        issues.push(ValidationIssue {
            path: "name".into(),
            message: "项目名不能为空".into(),
        });
    }
    if input.scm_type != ScmType::None && input.scm_url.trim().is_empty() {
        issues.push(ValidationIssue {
            path: "scm_url".into(),
            message: "仓库 URL 不能为空".into(),
        });
    }
    if matches!(input.scm_type, ScmType::Svn | ScmType::None) && input.default_branch.is_some() {
        issues.push(ValidationIssue {
            path: "default_branch".into(),
            message: "该项目类型无分支概念，不支持默认分支".into(),
        });
    }
    issues
}

pub(crate) fn validate_update(
    project: &Project,
    input: &UpdateProjectInput,
) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    if let Some(url) = input.scm_url.as_deref() {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            issues.push(ValidationIssue {
                path: "scm_url".into(),
                message: "仓库 URL 不能为空".into(),
            });
        } else if !(trimmed.starts_with("http://") || trimmed.starts_with("https://"))
            || trimmed.len() <= trimmed.find("://").map_or(0, |index| index + 3)
        {
            issues.push(ValidationIssue {
                path: "scm_url".into(),
                message: "仓库 URL 需以 http:// 或 https:// 开头".into(),
            });
        }
    }
    if matches!(project.scm_type, ScmType::Svn | ScmType::None)
        && input.default_branch.as_ref().is_some_and(Option::is_some)
    {
        issues.push(ValidationIssue {
            path: "default_branch".into(),
            message: "该项目类型无分支概念，不支持默认分支".into(),
        });
    }
    issues
}

fn validate_secret_name(name: &str) -> Result<(), Error> {
    if sisyphus_model::variables::is_valid_name(name) {
        Ok(())
    } else {
        Err(Error::Validation(vec![ValidationIssue {
            path: "secret".into(),
            message: "机密名须为非空、由字母数字与下划线组成（env 键字符集）".into(),
        }]))
    }
}

fn permission_label(permission: Permission) -> &'static str {
    match permission {
        Permission::View => "查看项目",
        Permission::Run => "触发/取消构建",
        Permission::Manage => "项目管理操作",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(scm_type: ScmType) -> Project {
        Project {
            id: 1,
            name: "demo".into(),
            scm_type,
            scm_url: "https://example.com/repo".into(),
            default_branch: Some("main".into()),
            created_at: 1,
            updated_at: 1,
            pipeline_count: 0,
        }
    }

    #[test]
    fn project_validation_is_backend_neutral() {
        let create = CreateProjectInput {
            name: " ".into(),
            scm_type: ScmType::Svn,
            scm_url: " ".into(),
            default_branch: Some("trunk".into()),
            scm_username: None,
            scm_password: None,
        };
        let issues = validate_create(&create);
        assert_eq!(
            issues
                .iter()
                .map(|issue| issue.path.as_str())
                .collect::<Vec<_>>(),
            ["name", "scm_url", "default_branch"]
        );

        let update = UpdateProjectInput {
            scm_url: Some("ssh://example.com/repo".into()),
            default_branch: Some(Some("main".into())),
        };
        let issues = validate_update(&project(ScmType::None), &update);
        assert_eq!(
            issues
                .iter()
                .map(|issue| issue.path.as_str())
                .collect::<Vec<_>>(),
            ["scm_url", "default_branch"]
        );
    }
}
