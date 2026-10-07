//! 用户身份、用户管理、审计与全局配置应用能力。
//!
//! HTTP adapter 只处理协议形态；会话生命周期、密码、用户状态、审计副作用
//! 以及 SQLite/PostgreSQL dispatch 都收口在本模块。

use std::{path::PathBuf, sync::Arc, sync::OnceLock};

use sisyphus_storage::object_store::s3::S3Client;
use sisyphus_store::instance_settings::{
    ArtifactTransferLimits, InstanceSettings, InstanceSettingsRepo, InstanceSettingsUpdate,
    SmtpPasswordUpdate, SmtpSettingsUpdate,
};
use sisyphus_store::{
    PostgresStore, SqliteStore,
    database::StoreError,
    security::{
        audit::{AuditEntry, AuditEvent, AuditQuery},
        users::User,
    },
    smtp_config::{SmtpConfigRow, SmtpTls},
};

/// Saved settings compared with the immutable snapshot used by this process.
pub(crate) struct InstanceSettingsView {
    pub saved: InstanceSettings,
    pub effective: InstanceSettings,
    pub pending_restart: Vec<&'static str>,
}

/// Saved artifact settings and the effective transfer snapshot.
pub(crate) struct ArtifactTransferSettingsView {
    pub saved: ArtifactTransferLimits,
    pub effective: ArtifactTransferLimits,
    pub pending_restart: Vec<&'static str>,
}

use crate::{
    auth::{
        LoginRateLimiter, TokenFamily, generate_session_id, hash_password, session_id_hash,
        session_ttl_ms, token_family, token_hash, verify_password,
    },
    security::MasterKey,
};

const SESSION_ID_ATTEMPTS: usize = 3;
const MIN_PASSWORD_LEN: usize = 8;

/// 应用输入校验问题。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ValidationIssue {
    pub path: String,
    pub message: String,
}

/// HTTP adapter 用于选择稳定错误摘要的校验类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ValidationKind {
    Credentials,
    Password,
    Smtp,
    InstanceSettings,
    BuildStorage,
    ArtifactTransfer,
}

/// 应用错误，不暴露 HTTP 或数据库驱动类型。
#[derive(Debug)]
pub(crate) enum Error {
    Validation(ValidationKind, Vec<ValidationIssue>),
    Unauthorized,
    Forbidden(String),
    NotFound(String),
    Precondition(String),
    Conflict(String),
    RateLimited(i64),
    Storage,
    SessionGeneration,
    Encryption,
    S3NotConfigured,
}

fn store_error(error: StoreError) -> Error {
    match error {
        StoreError::Unique(message) | StoreError::Conflict(message) => Error::Conflict(message),
        StoreError::PreconditionFailed(message) => Error::Precondition(message),
        StoreError::NotFound(message) => Error::NotFound(message),
        other => {
            tracing::error!(error = %other, "身份应用持久化失败");
            Error::Storage
        }
    }
}

/// 用户创建输入。
#[derive(Debug, Clone)]
pub(crate) struct CreateUserInput {
    pub username: String,
    pub password: String,
    pub is_admin: bool,
    pub now: i64,
}

/// 登录输入。
#[derive(Debug, Clone)]
pub(crate) struct LoginInput {
    pub ip: String,
    pub username: String,
    pub password: String,
    pub remember_me: bool,
    pub now: i64,
}

/// 登录结果；明文 session id 只用于设置 cookie。
#[derive(Debug, Clone)]
pub(crate) struct LoginResult {
    pub user: User,
    pub session_id: String,
    pub remember_me: bool,
}

/// 已认证会话结果。
#[derive(Debug, Clone)]
pub(crate) struct SessionAuthentication {
    pub user: User,
    pub id_hash: String,
    pub session_id: String,
    pub remember_me: bool,
}

/// 脱敏 SMTP 配置。
#[derive(Debug, Clone)]
pub(crate) struct SmtpConfigView {
    pub host: String,
    pub port: i64,
    pub username: Option<String>,
    pub tls: SmtpTls,
    pub from_address: String,
    pub password_set: bool,
}

impl From<SmtpConfigRow> for SmtpConfigView {
    fn from(row: SmtpConfigRow) -> Self {
        Self {
            host: row.host,
            port: row.port,
            username: row.username,
            tls: row.tls,
            from_address: row.from_address,
            password_set: row.password_ciphertext.is_some(),
        }
    }
}

/// SMTP 全量写入输入；凭据不实现 Debug。
#[derive(Clone)]
pub(crate) struct PutSmtpInput {
    pub host: String,
    pub port: i64,
    pub username: Option<String>,
    pub tls: SmtpTls,
    pub from_address: String,
    pub password: Option<String>,
    pub now: i64,
}

/// S3 非机密配置视图。
#[derive(Debug, Clone)]
pub(crate) struct S3View {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub path_style: bool,
}

/// S3 自检单项。
#[derive(Debug, Clone)]
pub(crate) struct S3Check {
    pub op: String,
    pub ok: bool,
    pub detail: Option<String>,
}

/// S3 自检报告。
#[derive(Debug, Clone)]
pub(crate) struct S3TestReport {
    pub ok: bool,
    pub checks: Vec<S3Check>,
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

/// 后端中立的用户身份与全局管理应用能力。
#[derive(Clone)]
pub(crate) struct Application {
    backend: Backend,
    master_key: MasterKeySource,
    effective_settings: InstanceSettings,
    effective_artifact_transfer: ArtifactTransferLimits,
    login_limiter: LoginRateLimiter,
    s3: Option<Arc<S3Client>>,
    effective_storage: sisyphus_store::instance_settings::BuildStorageSettings,
    storage_data_dir: PathBuf,
}

impl std::fmt::Debug for Application {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentityApplication")
            .field(
                "backend",
                &match self.backend {
                    Backend::Sqlite(_) => "sqlite",
                    Backend::Postgres(_) => "postgresql",
                },
            )
            .field("effective_settings", &self.effective_settings)
            .field("s3_configured", &self.s3.is_some())
            .finish_non_exhaustive()
    }
}

impl Application {
    pub(crate) fn sqlite(
        persistence: SqliteStore,
        master_key: MasterKey,
        effective_settings: InstanceSettings,
        s3: Option<Arc<S3Client>>,
    ) -> Self {
        Self {
            backend: Backend::Sqlite(persistence),
            master_key: MasterKeySource::Ready(master_key),
            effective_settings,
            effective_artifact_transfer: ArtifactTransferLimits::default(),
            login_limiter: LoginRateLimiter::new(),
            s3,
            effective_storage: crate::build_storage::default_storage(),
            storage_data_dir: PathBuf::new(),
        }
    }

    pub(crate) fn postgres(
        persistence: Arc<tokio::sync::RwLock<Option<PostgresStore>>>,
        master_key_path: PathBuf,
        effective_settings: InstanceSettings,
        s3: Option<Arc<S3Client>>,
    ) -> Self {
        Self {
            backend: Backend::Postgres(persistence),
            master_key: MasterKeySource::Path(master_key_path),
            effective_settings,
            effective_artifact_transfer: ArtifactTransferLimits::default(),
            login_limiter: LoginRateLimiter::new(),
            s3,
            effective_storage: crate::build_storage::default_storage(),
            storage_data_dir: PathBuf::new(),
        }
    }

    pub(crate) fn with_s3(mut self, s3: Option<Arc<S3Client>>) -> Self {
        self.s3 = s3;
        self
    }

    pub(crate) fn with_storage(
        mut self,
        storage: sisyphus_store::instance_settings::BuildStorageSettings,
        data_dir: PathBuf,
    ) -> Self {
        self.effective_storage = storage;
        self.storage_data_dir = data_dir;
        self
    }

    pub(crate) async fn storage_settings(
        &self,
    ) -> Result<crate::build_storage::SettingsView, Error> {
        let saved = self
            .settings_repo()
            .await?
            .get_build_storage()
            .await
            .map_err(store_error)?;
        crate::build_storage::SettingsView::new(
            &saved,
            &self.effective_storage,
            &self.master_key()?,
        )
    }

    pub(crate) async fn put_storage(
        &self,
        actor: &str,
        input: crate::build_storage::StorageInput,
    ) -> Result<(), Error> {
        let repo = self.settings_repo().await?;
        let previous = repo.get_build_storage().await.map_err(store_error)?;
        let settings = crate::build_storage::validate(
            input,
            &previous,
            &self.master_key()?,
            &self.storage_data_dir,
        )
        .await?;
        if self.effective_storage.build_data_backend == "s3"
            && (settings.s3_endpoint != self.effective_storage.s3_endpoint
                || settings.s3_region != self.effective_storage.s3_region
                || settings.s3_bucket != self.effective_storage.s3_bucket
                || settings.s3_prefix != self.effective_storage.s3_prefix)
        {
            return Err(Error::Conflict(
                "当前 S3 快照仍可创建构建；请先保存本地共同后端并重启，再修改或清除 S3 身份".into(),
            ));
        }
        repo.set_build_storage(
            &previous,
            &settings,
            actor,
            sisyphus_store::database::now_ms(),
        )
        .await
        .map_err(store_error)
    }

    pub(crate) fn with_artifact_transfer(mut self, effective: ArtifactTransferLimits) -> Self {
        self.effective_artifact_transfer = effective;
        self
    }

    fn artifact_transfer_view(
        &self,
        saved: ArtifactTransferLimits,
    ) -> ArtifactTransferSettingsView {
        let effective = self.effective_artifact_transfer;
        let pending_restart = saved
            .fields()
            .into_iter()
            .zip(effective.fields())
            .filter_map(|((field, saved), (_, active))| (saved != active).then_some(field))
            .collect();
        ArtifactTransferSettingsView {
            saved,
            effective,
            pending_restart,
        }
    }

    pub(crate) async fn artifact_transfer_settings(
        &self,
    ) -> Result<ArtifactTransferSettingsView, Error> {
        let saved = self
            .settings_repo()
            .await?
            .get_artifact_transfer()
            .await
            .map_err(store_error)?;
        Ok(self.artifact_transfer_view(saved))
    }

    pub(crate) async fn put_artifact_transfer_settings(
        &self,
        actor: &str,
        limits: ArtifactTransferLimits,
        now: i64,
    ) -> Result<ArtifactTransferSettingsView, Error> {
        limits.validate().map_err(|errors| {
            Error::Validation(
                ValidationKind::ArtifactTransfer,
                errors
                    .into_iter()
                    .map(|(path, message)| ValidationIssue {
                        path: path.into(),
                        message,
                    })
                    .collect(),
            )
        })?;
        self.settings_repo()
            .await?
            .set_artifact_transfer(limits, actor, now)
            .await
            .map_err(store_error)?;
        Ok(self.artifact_transfer_view(limits))
    }

    async fn settings_repo(&self) -> Result<InstanceSettingsRepo, Error> {
        match &self.backend {
            Backend::Sqlite(store) => Ok(store.instance_settings()),
            Backend::Postgres(ready) => ready
                .read()
                .await
                .as_ref()
                .map(PostgresStore::instance_settings)
                .ok_or_else(|| Error::Forbidden("实例尚未初始化".into())),
        }
    }

    fn settings_view(&self, saved: InstanceSettings) -> InstanceSettingsView {
        let mut pending_restart = Vec::new();
        if saved.registration_enabled != self.effective_settings.registration_enabled {
            pending_restart.push("registration_enabled");
        }
        if saved.metrics_auth != self.effective_settings.metrics_auth {
            pending_restart.push("metrics_auth");
        }
        for (field, changed) in [
            (
                "runtime.orphan_grace_minutes",
                saved.runtime.orphan_grace_minutes
                    != self.effective_settings.runtime.orphan_grace_minutes,
            ),
            (
                "runtime.poll_interval_minutes",
                saved.runtime.poll_interval_minutes
                    != self.effective_settings.runtime.poll_interval_minutes,
            ),
            (
                "runtime.retention_days",
                saved.runtime.retention_days != self.effective_settings.runtime.retention_days,
            ),
            (
                "runtime.log_retention_days",
                saved.runtime.log_retention_days
                    != self.effective_settings.runtime.log_retention_days,
            ),
        ] {
            if changed {
                pending_restart.push(field);
            }
        }
        InstanceSettingsView {
            saved,
            effective: self.effective_settings,
            pending_restart,
        }
    }

    pub(crate) async fn instance_settings(&self) -> Result<InstanceSettingsView, Error> {
        let saved = self
            .settings_repo()
            .await?
            .get()
            .await
            .map_err(store_error)?;
        Ok(self.settings_view(saved))
    }

    pub(crate) async fn put_instance_settings(
        &self,
        actor: &str,
        settings: InstanceSettingsUpdate,
        now: i64,
    ) -> Result<InstanceSettingsView, Error> {
        let errors = settings.validation_errors();
        if !errors.is_empty() {
            return Err(Error::Validation(
                ValidationKind::InstanceSettings,
                errors
                    .into_iter()
                    .map(|(path, message)| ValidationIssue {
                        path: path.into(),
                        message: message.into(),
                    })
                    .collect(),
            ));
        }
        let saved = self
            .settings_repo()
            .await?
            .update(settings, actor, now)
            .await
            .map_err(store_error)?;
        Ok(self.settings_view(saved))
    }

    async fn postgres_store(&self) -> Result<PostgresStore, Error> {
        let Backend::Postgres(store) = &self.backend else {
            unreachable!("postgres adapter requested for sqlite application")
        };
        store.read().await.clone().ok_or(Error::Unauthorized)
    }

    async fn audit(
        &self,
        at: i64,
        actor: &str,
        event: AuditEvent,
        detail: Option<&str>,
    ) -> Result<(), Error> {
        match &self.backend {
            Backend::Sqlite(store) => store
                .audit()
                .insert(at, actor, event, None, detail)
                .await
                .map(|_| ())
                .map_err(store_error),
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .identity()
                .audit(at, actor, event.as_str(), None, detail)
                .await
                .map_err(store_error),
        }
    }

    pub(crate) async fn register(
        &self,
        username: String,
        password: String,
        now: i64,
    ) -> Result<User, Error> {
        if !self.effective_settings.registration_enabled {
            return Err(Error::Forbidden(
                "注册开关未开启：账号由全局管理员创建".into(),
            ));
        }
        let initialized = match &self.backend {
            Backend::Sqlite(store) => store.users().count().await.map_err(store_error)? > 0,
            Backend::Postgres(_) => {
                let store = self.postgres_store().await.map_err(|_| {
                    Error::Forbidden("注册不可用：请先完成初始化引导（创建全局管理员）".into())
                })?;
                let setup_needed = store.auth().setup_needed().await.map_err(|error| {
                    tracing::error!(%error, "PostgreSQL Setup 状态读取失败");
                    Error::Storage
                })?;
                !setup_needed
                    && !store
                        .identity()
                        .list_users()
                        .await
                        .map_err(store_error)?
                        .is_empty()
            }
        };
        if !initialized {
            return Err(Error::Forbidden(
                "注册不可用：请先完成初始化引导（创建全局管理员）".into(),
            ));
        }
        let actor = username.trim().to_owned();
        self.create_user(
            &actor,
            CreateUserInput {
                username,
                password,
                is_admin: false,
                now,
            },
        )
        .await
    }

    pub(crate) async fn login(&self, input: LoginInput) -> Result<LoginResult, Error> {
        let username = input.username.trim().to_owned();
        if self.setup_needed().await? {
            return Err(Error::Forbidden("请先完成数据库初始化".into()));
        }
        if let Some(remaining) = self
            .login_limiter
            .check_login(&input.ip, &username, input.now)
        {
            self.audit(input.now, &username, AuditEvent::LoginFailure, None)
                .await?;
            return Err(Error::RateLimited(remaining));
        }

        let user = match &self.backend {
            Backend::Sqlite(store) => store
                .users()
                .get_by_username(&username)
                .await
                .map_err(store_error)?,
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .auth()
                .user_by_name(&username)
                .await
                .map_err(|error| {
                    tracing::error!(%error, "PostgreSQL 用户读取失败");
                    Error::Storage
                })?,
        };
        let valid = match &user {
            Some(user) if !user.disabled => {
                verify_password(&input.password, &user.password_hash).await
            }
            _ => {
                verify_password(&input.password, dummy_hash().await).await;
                false
            }
        };
        if !valid {
            self.login_limiter
                .record_login_failure(&input.ip, &username, input.now);
            self.audit(input.now, &username, AuditEvent::LoginFailure, None)
                .await?;
            return Err(Error::Unauthorized);
        }
        let user = user.expect("valid login has a user");
        self.login_limiter
            .record_login_success(&input.ip, &username);
        self.audit(input.now, &username, AuditEvent::LoginSuccess, None)
            .await?;

        for _ in 0..SESSION_ID_ATTEMPTS {
            let session_id = generate_session_id();
            let result = match &self.backend {
                Backend::Sqlite(store) => store
                    .sessions()
                    .insert(
                        &session_id_hash(&session_id),
                        user.id,
                        input.now,
                        input.now + session_ttl_ms(input.remember_me),
                        input.remember_me,
                    )
                    .await
                    .map_err(store_error),
                Backend::Postgres(_) => self
                    .postgres_store()
                    .await?
                    .auth()
                    .insert_session_at(
                        &session_id_hash(&session_id),
                        user.id,
                        input.now,
                        input.now + session_ttl_ms(input.remember_me),
                        input.remember_me,
                    )
                    .await
                    .map_err(store_error),
            };
            match result {
                Ok(()) => {
                    return Ok(LoginResult {
                        user,
                        session_id,
                        remember_me: input.remember_me,
                    });
                }
                Err(Error::Conflict(_)) => continue,
                Err(error) => return Err(error),
            }
        }
        Err(Error::SessionGeneration)
    }

    pub(crate) async fn authenticate_pat(&self, token: &str, now: i64) -> Result<User, Error> {
        if token_family(token) != Some(TokenFamily::Pat) {
            return Err(Error::Unauthorized);
        }
        match &self.backend {
            Backend::Sqlite(store) => {
                let pat = store
                    .pats()
                    .find_valid_by_hash(&token_hash(token), now)
                    .await
                    .map_err(store_error)?
                    .ok_or(Error::Unauthorized)?;
                active_user(
                    store
                        .users()
                        .get_by_id(pat.user_id)
                        .await
                        .map_err(store_error)?,
                )
            }
            Backend::Postgres(_) => active_user(
                self.postgres_store()
                    .await?
                    .identity()
                    .find_valid_pat(&token_hash(token), now)
                    .await
                    .map_err(store_error)?,
            ),
        }
    }

    pub(crate) async fn authenticate_session(
        &self,
        session_id: &str,
        now: i64,
    ) -> Result<SessionAuthentication, Error> {
        let id_hash = session_id_hash(session_id);
        let (user, remember_me) = match &self.backend {
            Backend::Sqlite(store) => {
                let session = store
                    .sessions()
                    .get_valid(&id_hash, now)
                    .await
                    .map_err(store_error)?
                    .ok_or(Error::Unauthorized)?;
                let user = active_user(
                    store
                        .users()
                        .get_by_id(session.user_id)
                        .await
                        .map_err(store_error)?,
                )?;
                store
                    .sessions()
                    .touch(&id_hash, now + session_ttl_ms(session.remember_me))
                    .await
                    .map_err(store_error)?;
                (user, session.remember_me)
            }
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .auth()
                .session_user_at(
                    &id_hash,
                    now,
                    now + session_ttl_ms(false),
                    now + session_ttl_ms(true),
                )
                .await
                .map_err(store_error)?
                .ok_or(Error::Unauthorized)?,
        };
        Ok(SessionAuthentication {
            user,
            id_hash,
            session_id: session_id.to_owned(),
            remember_me,
        })
    }

    pub(crate) async fn logout(
        &self,
        id_hash: Option<&str>,
        actor: &str,
        now: i64,
    ) -> Result<(), Error> {
        let Some(id_hash) = id_hash else {
            return Ok(());
        };
        match &self.backend {
            Backend::Sqlite(store) => store
                .sessions()
                .delete(id_hash)
                .await
                .map_err(store_error)?,
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .auth()
                .delete_session(id_hash)
                .await
                .map_err(|error| {
                    tracing::error!(%error, "PostgreSQL 会话删除失败");
                    Error::Storage
                })?,
        }
        self.audit(now, actor, AuditEvent::Logout, None).await
    }

    pub(crate) async fn change_password(
        &self,
        user_id: i64,
        current_password: &str,
        new_password: &str,
    ) -> Result<(), Error> {
        validate_password("new_password", new_password)?;
        let user = self.user_by_id(user_id).await?.ok_or(Error::Unauthorized)?;
        if !verify_password(current_password, &user.password_hash).await {
            return Err(Error::Forbidden("当前密码不正确".into()));
        }
        let hash = hash_password(new_password).await;
        self.set_password(user_id, &hash).await
    }

    pub(crate) async fn list_users(&self) -> Result<Vec<User>, Error> {
        match &self.backend {
            Backend::Sqlite(store) => store.users().list().await.map_err(store_error),
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .identity()
                .list_users()
                .await
                .map_err(store_error),
        }
    }

    pub(crate) async fn create_user(
        &self,
        actor: &str,
        input: CreateUserInput,
    ) -> Result<User, Error> {
        validate_account(&input.username, &input.password)?;
        let username = input.username.trim();
        let hash = hash_password(&input.password).await;
        let user = match &self.backend {
            Backend::Sqlite(store) => store
                .users()
                .create(username, &hash, input.is_admin)
                .await
                .map_err(store_error)?,
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .identity()
                .create_user(username, &hash, input.is_admin)
                .await
                .map_err(store_error)?,
        };
        let detail = serde_json::json!({ "username": user.username }).to_string();
        self.audit(input.now, actor, AuditEvent::UserCreated, Some(&detail))
            .await?;
        Ok(user)
    }

    pub(crate) async fn set_user_disabled(
        &self,
        actor: &str,
        name: &str,
        disabled: bool,
        now: i64,
    ) -> Result<User, Error> {
        let user = self
            .user_by_name(name)
            .await?
            .ok_or_else(|| Error::NotFound(format!("用户 {name} 不存在")))?;
        let updated = match &self.backend {
            Backend::Sqlite(store) => store
                .users()
                .set_disabled(user.id, disabled)
                .await
                .map_err(store_error)?,
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .identity()
                .set_user_disabled(user.id, disabled)
                .await
                .map_err(store_error)?,
        }
        .ok_or_else(|| Error::NotFound(format!("用户 {name} 不存在")))?;
        let detail = serde_json::json!({ "username": user.username }).to_string();
        self.audit(
            now,
            actor,
            if disabled {
                AuditEvent::UserDisabled
            } else {
                AuditEvent::UserEnabled
            },
            Some(&detail),
        )
        .await?;
        Ok(updated)
    }

    pub(crate) async fn reset_password(
        &self,
        actor: &str,
        name: &str,
        new_password: &str,
        now: i64,
    ) -> Result<(), Error> {
        validate_password("new_password", new_password)?;
        let user = self
            .user_by_name(name)
            .await?
            .ok_or_else(|| Error::NotFound(format!("用户 {name} 不存在")))?;
        self.set_password(user.id, &hash_password(new_password).await)
            .await?;
        let detail = serde_json::json!({ "username": user.username }).to_string();
        self.audit(now, actor, AuditEvent::PasswordReset, Some(&detail))
            .await
    }

    pub(crate) async fn directory(
        &self,
        user_id: i64,
        is_admin: bool,
    ) -> Result<Vec<(i64, String)>, Error> {
        let may_read = if is_admin {
            true
        } else {
            match &self.backend {
                Backend::Sqlite(store) => store
                    .members()
                    .is_any_project_admin(user_id)
                    .await
                    .map_err(store_error)?,
                Backend::Postgres(_) => self
                    .postgres_store()
                    .await?
                    .business_management()
                    .is_any_project_admin(user_id)
                    .await
                    .map_err(store_error)?,
            }
        };
        if !may_read {
            return Err(Error::Forbidden(
                "用户目录仅项目或全局管理员可读（成员分配用）".into(),
            ));
        }
        match &self.backend {
            Backend::Sqlite(store) => store.users().list_directory().await.map_err(store_error),
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .identity()
                .list_user_directory()
                .await
                .map_err(store_error),
        }
    }

    pub(crate) async fn query_audit(
        &self,
        filter: AuditQuery,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<AuditEntry>, Error> {
        match &self.backend {
            Backend::Sqlite(store) => store
                .audit()
                .query(&filter, limit, offset)
                .await
                .map_err(store_error),
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .identity()
                .query_audit(&filter, limit, offset)
                .await
                .map_err(store_error),
        }
    }

    pub(crate) async fn smtp_config(&self) -> Result<Option<SmtpConfigView>, Error> {
        Ok(self
            .settings_repo()
            .await?
            .get_smtp()
            .await
            .map_err(store_error)?
            .map(Into::into))
    }

    pub(crate) async fn put_smtp(
        &self,
        actor: &str,
        input: PutSmtpInput,
    ) -> Result<SmtpConfigView, Error> {
        validate_smtp(&input)?;
        let password = match input.password.as_deref() {
            None => SmtpPasswordUpdate::Keep,
            Some("") => SmtpPasswordUpdate::Clear,
            Some(password) => SmtpPasswordUpdate::Replace(
                crate::security::encrypt(&self.master_key()?, password.as_bytes())
                    .map_err(|_| Error::Encryption)?,
            ),
        };
        self.settings_repo()
            .await?
            .set_smtp(
                SmtpSettingsUpdate {
                    host: input.host,
                    port: input.port,
                    username: input.username,
                    tls: input.tls,
                    from_address: input.from_address,
                    password,
                },
                actor,
                input.now,
            )
            .await
            .map(Into::into)
            .map_err(store_error)
    }

    pub(crate) fn s3_config(&self) -> Option<S3View> {
        self.s3.as_ref().map(|s3| {
            let view = s3.public_view();
            S3View {
                endpoint: view.endpoint,
                region: view.region,
                bucket: view.bucket,
                prefix: view.prefix,
                path_style: view.path_style,
            }
        })
    }

    pub(crate) async fn test_s3(
        &self,
        input: Option<crate::build_storage::StorageInput>,
    ) -> Result<S3TestReport, Error> {
        let candidate;
        let s3 = if let Some(input) = input {
            let previous = self
                .settings_repo()
                .await?
                .get_build_storage()
                .await
                .map_err(store_error)?;
            let key = self.master_key()?;
            let settings =
                crate::build_storage::validate(input, &previous, &key, &self.storage_data_dir)
                    .await?;
            let configured =
                crate::build_storage::decode(&settings, &key)?.ok_or(Error::S3NotConfigured)?;
            candidate = S3Client::new(&configured)
                .map_err(|_| Error::Validation(ValidationKind::BuildStorage, vec![]))?;
            &candidate
        } else {
            self.s3.as_deref().ok_or(Error::S3NotConfigured)?
        };
        let report = s3.test_connection().await;
        Ok(S3TestReport {
            ok: report.ok,
            checks: report
                .checks
                .into_iter()
                .map(|check| S3Check {
                    op: check.op,
                    ok: check.ok,
                    detail: check
                        .detail
                        .map(|_| "S3 操作失败，请检查连接及后端权限".into()),
                })
                .collect(),
        })
    }

    fn master_key(&self) -> Result<MasterKey, Error> {
        match &self.master_key {
            MasterKeySource::Ready(key) => Ok(*key),
            MasterKeySource::Path(path) => {
                crate::security::ensure_master_key(path).map_err(|error| {
                    tracing::error!(%error, "主密钥读取失败");
                    Error::Encryption
                })
            }
        }
    }

    async fn setup_needed(&self) -> Result<bool, Error> {
        match &self.backend {
            Backend::Sqlite(store) => store.users().setup_needed().await.map_err(store_error),
            Backend::Postgres(store) => {
                let Some(store) = store.read().await.clone() else {
                    return Ok(true);
                };
                store.auth().setup_needed().await.map_err(|error| {
                    tracing::error!(%error, "PostgreSQL Setup 状态读取失败");
                    Error::Storage
                })
            }
        }
    }

    async fn user_by_name(&self, name: &str) -> Result<Option<User>, Error> {
        match &self.backend {
            Backend::Sqlite(store) => store
                .users()
                .get_by_username(name)
                .await
                .map_err(store_error),
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .identity()
                .user_by_name(name)
                .await
                .map_err(store_error),
        }
    }

    async fn user_by_id(&self, id: i64) -> Result<Option<User>, Error> {
        match &self.backend {
            Backend::Sqlite(store) => store.users().get_by_id(id).await.map_err(store_error),
            Backend::Postgres(_) => self
                .postgres_store()
                .await?
                .identity()
                .user_by_id(id)
                .await
                .map_err(store_error),
        }
    }

    async fn set_password(&self, id: i64, hash: &str) -> Result<(), Error> {
        match &self.backend {
            Backend::Sqlite(store) => {
                store
                    .users()
                    .set_password(id, hash)
                    .await
                    .map_err(store_error)?;
            }
            Backend::Postgres(_) => {
                self.postgres_store()
                    .await?
                    .identity()
                    .set_user_password(id, hash)
                    .await
                    .map_err(store_error)?;
            }
        }
        Ok(())
    }
}

fn active_user(user: Option<User>) -> Result<User, Error> {
    match user {
        Some(user) if !user.disabled => Ok(user),
        _ => Err(Error::Unauthorized),
    }
}

fn validate_account(username: &str, password: &str) -> Result<(), Error> {
    let mut issues = Vec::new();
    let username = username.trim();
    if username.is_empty()
        || username.chars().count() > 64
        || !username
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    {
        issues.push(ValidationIssue {
            path: "username".into(),
            message: "用户名须为 1-64 位字母、数字或 _ . -（trim 后生效）".into(),
        });
    }
    if let Some(issue) = password_issue("password", password) {
        issues.push(issue);
    }
    if issues.is_empty() {
        Ok(())
    } else {
        Err(Error::Validation(ValidationKind::Credentials, issues))
    }
}

fn validate_password(path: &str, password: &str) -> Result<(), Error> {
    match password_issue(path, password) {
        Some(issue) => Err(Error::Validation(ValidationKind::Password, vec![issue])),
        None => Ok(()),
    }
}

fn password_issue(path: &str, password: &str) -> Option<ValidationIssue> {
    (password.chars().count() < MIN_PASSWORD_LEN).then(|| ValidationIssue {
        path: path.into(),
        message: format!("密码最小长度 {MIN_PASSWORD_LEN}（无复杂度规则）"),
    })
}

fn validate_smtp(input: &PutSmtpInput) -> Result<(), Error> {
    let mut issues = Vec::new();
    if input.host.trim().is_empty() {
        issues.push(ValidationIssue {
            path: "host".into(),
            message: "SMTP 主机不能为空".into(),
        });
    }
    if !(1..=65535).contains(&input.port) {
        issues.push(ValidationIssue {
            path: "port".into(),
            message: "端口须在 1..=65535".into(),
        });
    }
    if input.from_address.trim().is_empty() {
        issues.push(ValidationIssue {
            path: "from_address".into(),
            message: "发件人地址不能为空".into(),
        });
    }
    if issues.is_empty() {
        Ok(())
    } else {
        Err(Error::Validation(ValidationKind::Smtp, issues))
    }
}

async fn dummy_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    if let Some(hash) = HASH.get() {
        return hash;
    }
    let hash = hash_password("invalid-account").await;
    let _ = HASH.set(hash);
    HASH.get().expect("dummy hash initialized")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn application_contract_creates_authenticates_and_audits_a_user() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
        let dir = crate::test_tempdir::tempdir_in(root).expect("data dir");
        let persistence = SqliteStore::open(dir.path()).await.expect("migration");
        persistence
            .users()
            .create_first_admin("setup-admin", &hash_password("setup-password").await)
            .await
            .expect("setup admin")
            .expect("setup available");
        let app = Application::sqlite(
            persistence,
            MasterKey::generate(),
            InstanceSettings::default(),
            None,
        );

        let created = app
            .create_user(
                "setup-admin",
                CreateUserInput {
                    username: "alice".into(),
                    password: "alice-password".into(),
                    is_admin: false,
                    now: 1_700_000_000_000,
                },
            )
            .await
            .expect("create user");
        let login = app
            .login(LoginInput {
                ip: "127.0.0.1".into(),
                username: "alice".into(),
                password: "alice-password".into(),
                remember_me: false,
                now: 1_700_000_000_100,
            })
            .await
            .expect("login");
        let authenticated = app
            .authenticate_session(&login.session_id, 1_700_000_000_200)
            .await
            .expect("session");

        assert_eq!(created.username, "alice");
        assert_eq!(authenticated.user.username, "alice");
        let events = app
            .query_audit(Default::default(), 50, 0)
            .await
            .expect("audit");
        assert!(events.iter().any(|event| event.event == "user_created"));
        assert!(events.iter().any(|event| event.event == "login_success"));
    }
}
