//! 初始化引导应用能力。
//!
//! HTTP adapter 只处理请求/响应协议；SQLite 与 PostgreSQL 的初始化状态、
//! 本次启动凭据和后端差异统一从这里进入。

use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use sisyphus_store::{
    PostgresStore, SqliteStore,
    instance_settings::RuntimePolicy,
    object_store::{S3BackendIdentity, S3Client},
    postgres::{Connection, InstanceLock, PgError},
};

use crate::{
    config::{Config, ConfigSource, FileConfig},
    database_config::{DatabaseConfig, DatabaseFile, PostgresFile, PostgresSettings, PostgresTls},
    setup_access::{SetupAccess, VerifyResult},
};

#[derive(Debug)]
pub(crate) enum Error {
    NotFound,
    Unauthorized,
    Validation {
        message: String,
        issues: Vec<ValidationIssue>,
    },
    Conflict(String),
    Storage,
}

#[derive(Clone)]
enum Backend {
    Sqlite(SqliteStore),
    Dynamic {
        sqlite: Arc<tokio::sync::RwLock<Option<SqliteStore>>>,
        persistence: Arc<tokio::sync::RwLock<Option<PostgresStore>>>,
        database_lock: Arc<tokio::sync::Mutex<Option<InstanceLock>>>,
    },
}

/// 后端中立的 Setup 应用入口。
#[derive(Clone)]
pub(crate) struct Application {
    backend: Backend,
    access: Option<SetupAccess>,
    config: Arc<Config>,
    completion: Arc<tokio::sync::Mutex<()>>,
    completed: Arc<AtomicBool>,
    preparation_failed: Arc<AtomicBool>,
    prepared_choice: Arc<tokio::sync::RwLock<DatabaseConfig>>,
}

impl std::fmt::Debug for Application {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SetupApplication")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Value<T> {
    pub value: T,
    pub source: ConfigSource,
    pub editable: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct Secret {
    pub configured: bool,
    pub source: ConfigSource,
    pub editable: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct PostgresView {
    pub host: Value<String>,
    pub port: Value<u16>,
    pub database: Value<String>,
    pub username: Value<String>,
    pub password: Secret,
    pub tls: Value<String>,
    pub ca_path: Value<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct DatabaseView {
    pub backend: Value<String>,
    pub postgres: PostgresView,
}

#[derive(Debug, Clone)]
pub(crate) struct S3View {
    pub configured: bool,
    pub endpoint: Value<String>,
    pub region: Value<String>,
    pub bucket: Value<String>,
    pub prefix: Value<String>,
    pub path_style: Value<bool>,
    pub ca_path: Value<String>,
    pub access_key_id: Secret,
    pub secret_access_key: Secret,
}

#[derive(Debug, Clone)]
pub(crate) enum Phase {
    Unselected,
    PreparationFailed,
    DatabaseReady,
}

#[derive(Debug, Clone)]
pub(crate) struct ConfigView {
    pub state: Phase,
    pub database: Option<DatabaseView>,
    pub config_dir: Value<PathBuf>,
    pub data_dir: Value<PathBuf>,
    pub local_artifacts: Value<PathBuf>,
    pub master_key_path: Value<PathBuf>,
    pub retention_days: Value<i64>,
    pub log_retention_days: Value<i64>,
    pub build_data_backend: Value<String>,
    pub s3: S3View,
}

#[derive(Debug, Clone)]
pub(crate) struct ValidationIssue {
    pub path: String,
    pub message: String,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct PostgresInput {
    pub host: Option<String>,
    pub port: Option<u16>,
    pub database: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub tls: Option<String>,
    pub ca_path: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct S3Input {
    pub endpoint: Option<String>,
    pub region: Option<String>,
    pub bucket: Option<String>,
    pub prefix: Option<String>,
    pub access_key_id: Option<String>,
    pub secret_access_key: Option<String>,
    pub path_style: Option<bool>,
    pub ca_path: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct CompleteInput {
    pub username: String,
    pub password: String,
    pub database_backend: Option<String>,
    pub postgres: Option<PostgresInput>,
    pub retention_days: Option<i64>,
    pub log_retention_days: Option<i64>,
    pub build_data_backend: Option<String>,
    pub s3: Option<S3Input>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Completed {
    pub username: String,
    pub is_admin: bool,
    pub restart_required: bool,
}

impl Application {
    pub(crate) fn sqlite(
        persistence: SqliteStore,
        access: Option<SetupAccess>,
        mut config: Config,
        completion: Arc<tokio::sync::Mutex<()>>,
        setup_needed: bool,
    ) -> Self {
        config.database = DatabaseConfig::Sqlite;
        Self {
            prepared_choice: Arc::new(tokio::sync::RwLock::new(DatabaseConfig::Sqlite)),
            backend: Backend::Sqlite(persistence),
            access,
            config: Arc::new(config),
            completion,
            completed: Arc::new(AtomicBool::new(!setup_needed)),
            preparation_failed: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(crate) fn dynamic(
        persistence: Arc<tokio::sync::RwLock<Option<PostgresStore>>>,
        sqlite: Arc<tokio::sync::RwLock<Option<SqliteStore>>>,
        database_lock: Arc<tokio::sync::Mutex<Option<InstanceLock>>>,
        access: Option<SetupAccess>,
        config: Arc<Config>,
        completion: Arc<tokio::sync::Mutex<()>>,
        setup_needed: bool,
    ) -> Self {
        Self {
            prepared_choice: Arc::new(tokio::sync::RwLock::new(config.database.clone())),
            backend: Backend::Dynamic {
                persistence,
                sqlite,
                database_lock,
            },
            access,
            config,
            completion,
            completed: Arc::new(AtomicBool::new(!setup_needed)),
            preparation_failed: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(crate) fn with_config(mut self, mut config: Config) -> Self {
        if matches!(self.backend, Backend::Sqlite(_)) {
            config.database = DatabaseConfig::Sqlite;
        }
        self.config = Arc::new(config);
        self
    }

    pub(crate) async fn setup_needed(&self) -> Result<bool, Error> {
        if self.completed.load(Ordering::Acquire) {
            return Ok(false);
        }
        match &self.backend {
            Backend::Sqlite(persistence) => persistence.setup_needed().await.map_err(|error| {
                tracing::error!(%error, "SQLite Setup 状态读取失败");
                Error::Storage
            }),
            Backend::Dynamic { sqlite, .. } if sqlite.read().await.is_some() => sqlite
                .read()
                .await
                .as_ref()
                .unwrap()
                .setup_needed()
                .await
                .map_err(storage_error),
            Backend::Dynamic { persistence, .. } => match persistence.read().await.as_ref() {
                Some(store) => store.setup_needed().await.map_err(|error| {
                    tracing::error!(%error, "PostgreSQL Setup 状态读取失败");
                    Error::Storage
                }),
                None => Ok(true),
            },
        }
    }

    pub(crate) async fn verify(
        &self,
        token: &str,
        peer: IpAddr,
        now: i64,
    ) -> Result<VerifyResult, Error> {
        if !self.setup_needed().await? {
            return Err(Error::NotFound);
        }
        let access = self.access.as_ref().ok_or(Error::NotFound)?;
        Ok(access.verify(token, peer, now))
    }

    pub(crate) async fn ensure_needed(&self) -> Result<(), Error> {
        if self.setup_needed().await? {
            Ok(())
        } else {
            Err(Error::NotFound)
        }
    }

    pub(crate) async fn authorize(&self, grant: &str, now: i64) -> Result<(), Error> {
        self.require_grant(grant, now).await
    }

    pub(crate) fn take_startup_token(&self) -> Option<String> {
        self.access
            .as_ref()
            .and_then(SetupAccess::take_startup_token)
    }

    pub(crate) async fn config(&self, grant: &str, now: i64) -> Result<ConfigView, Error> {
        self.require_grant(grant, now).await?;
        let file = read_file(&self.config)?;
        let config = &self.config;
        let env = &config.setup_env;
        let cli = &config.setup_cli;
        let file_s3 = file.storage.s3.as_ref();
        let s3 = config.s3.as_ref();
        let secret = |configured, source| Secret {
            configured,
            source,
            editable: editable(source),
        };

        let state = if self.database_ready().await {
            Phase::DatabaseReady
        } else if self.preparation_failed.load(Ordering::Acquire)
            || matches!(self.config.database, DatabaseConfig::Postgres(_))
        {
            Phase::PreparationFailed
        } else {
            Phase::Unselected
        };
        let mut prepared_config = config.as_ref().clone();
        if matches!(state, Phase::DatabaseReady) {
            prepared_config.database = self.prepared_choice.read().await.clone();
        }
        let mut database = database_view(&prepared_config, &file);
        if matches!(state, Phase::DatabaseReady) {
            database.backend.editable = false;
            let pg = &mut database.postgres;
            pg.host.editable = false;
            pg.port.editable = false;
            pg.database.editable = false;
            pg.username.editable = false;
            pg.password.editable = false;
            pg.tls.editable = false;
            pg.ca_path.editable = false;
        }
        Ok(ConfigView {
            state,
            database: Some(database),
            config_dir: Value {
                value: config.config_dir.clone(),
                source: config.config_dir_source,
                editable: false,
            },
            data_dir: Value {
                value: config.data_dir.clone(),
                source: config.data_dir_source,
                editable: false,
            },
            local_artifacts: Value {
                value: config.data_dir.join(crate::config::ARTIFACTS_DIR),
                source: config.data_dir_source,
                editable: false,
            },
            master_key_path: Value {
                value: config.master_key_path.clone(),
                source: config.master_key_source,
                editable: false,
            },
            retention_days: value(
                RuntimePolicy::default().retention_days,
                ConfigSource::Default,
            ),
            log_retention_days: value(
                RuntimePolicy::default().log_retention_days,
                ConfigSource::Default,
            ),
            build_data_backend: value(
                config.build_data_backend.as_str().to_owned(),
                source(
                    cli.build_data_backend.is_some() || cli.log_archive_backend.is_some(),
                    env.build_data_backend.is_some() || env.log_archive_backend.is_some(),
                    file.storage.build_data_backend.is_some()
                        || file.storage.log_archive_backend.is_some(),
                ),
            ),
            s3: S3View {
                configured: s3.is_some(),
                endpoint: value(
                    s3.map(|value| value.endpoint.clone()).unwrap_or_default(),
                    source(
                        cli.s3_endpoint.is_some(),
                        env.s3_endpoint.is_some(),
                        file_s3.and_then(|value| value.endpoint.as_ref()).is_some(),
                    ),
                ),
                region: value(
                    s3.map(|value| value.region.clone()).unwrap_or_default(),
                    source(
                        cli.s3_region.is_some(),
                        env.s3_region.is_some(),
                        file_s3.and_then(|value| value.region.as_ref()).is_some(),
                    ),
                ),
                bucket: value(
                    s3.map(|value| value.bucket.clone()).unwrap_or_default(),
                    source(
                        cli.s3_bucket.is_some(),
                        env.s3_bucket.is_some(),
                        file_s3.and_then(|value| value.bucket.as_ref()).is_some(),
                    ),
                ),
                prefix: value(
                    s3.map(|value| value.prefix.clone()).unwrap_or_default(),
                    source(
                        cli.s3_prefix.is_some(),
                        env.s3_prefix.is_some(),
                        file_s3.and_then(|value| value.prefix.as_ref()).is_some(),
                    ),
                ),
                path_style: value(
                    s3.is_none_or(|value| value.path_style),
                    source(
                        cli.s3_path_style.is_some(),
                        env.s3_path_style.is_some(),
                        file_s3.and_then(|value| value.path_style).is_some(),
                    ),
                ),
                ca_path: value(
                    s3.and_then(|value| value.ca_path.as_ref())
                        .map(|path| path.display().to_string())
                        .unwrap_or_default(),
                    source(
                        cli.s3_ca_path.is_some(),
                        env.s3_ca_path.is_some(),
                        file_s3.and_then(|value| value.ca_path.as_ref()).is_some(),
                    ),
                ),
                access_key_id: secret(
                    s3.is_some(),
                    source(
                        cli.s3_access_key_id.is_some(),
                        env.s3_access_key_id.is_some(),
                        file_s3
                            .and_then(|value| value.access_key_id.as_ref())
                            .is_some(),
                    ),
                ),
                secret_access_key: secret(
                    s3.is_some(),
                    source(
                        cli.s3_secret_access_key.is_some(),
                        env.s3_secret_access_key.is_some(),
                        file_s3
                            .and_then(|value| value.secret_access_key.as_ref())
                            .is_some(),
                    ),
                ),
            },
        })
    }

    async fn database_ready(&self) -> bool {
        match &self.backend {
            Backend::Sqlite(_) => true,
            Backend::Dynamic {
                sqlite,
                persistence,
                ..
            } => sqlite.read().await.is_some() || persistence.read().await.is_some(),
        }
    }

    pub(crate) async fn initialize_database(
        &self,
        grant: &str,
        backend: Option<String>,
        postgres: Option<PostgresInput>,
    ) -> Result<(), Error> {
        let _guard = self.completion.lock().await;
        self.require_grant(grant, sisyphus_store::database::now_ms())
            .await?;
        let input = CompleteInput {
            username: String::new(),
            password: String::new(),
            database_backend: backend,
            postgres,
            retention_days: None,
            log_retention_days: None,
            build_data_backend: None,
            s3: None,
        };
        let result = self.prepare_database(&input).await;
        self.preparation_failed
            .store(result.is_err(), Ordering::Release);
        result
    }

    async fn prepare_database(&self, input: &CompleteInput) -> Result<(), Error> {
        let choice = self.submitted_database(input)?;
        if self.database_ready().await && *self.prepared_choice.read().await != choice {
            return Err(validation("数据库已就绪，不能切换初始化目标", vec![]));
        }
        match (&self.backend, &choice) {
            (Backend::Sqlite(_), DatabaseConfig::Sqlite) => Ok(()),
            (
                Backend::Dynamic {
                    sqlite,
                    persistence,
                    ..
                },
                DatabaseConfig::Sqlite,
            ) => {
                if persistence.read().await.is_some() {
                    return Err(validation("数据库已就绪，不能切换后端", vec![]));
                }
                if sqlite.read().await.is_some() {
                    return Ok(());
                }
                let store = SqliteStore::open(&self.config.data_dir)
                    .await
                    .map_err(storage_error)?;
                crate::security::ensure_master_key(&self.config.master_key_path)
                    .map_err(|error| internal("master key", &error))?;
                persist_database(&self.config, &choice)?;
                *self.prepared_choice.write().await = choice;
                *sqlite.write().await = Some(store);
                Ok(())
            }
            (
                Backend::Dynamic {
                    sqlite,
                    persistence,
                    database_lock,
                },
                DatabaseConfig::Postgres(settings),
            ) => {
                if sqlite.read().await.is_some() {
                    return Err(validation("数据库已就绪，不能切换后端", vec![]));
                }
                if persistence.read().await.is_some() {
                    return Ok(());
                }
                PostgresStore::probe(&connection(settings))
                    .await
                    .map_err(pg_error)?;
                crate::security::ensure_master_key(&self.config.master_key_path)
                    .map_err(|error| internal("master key", &error))?;
                let identity_path = self.config.data_dir.join("installation.id");
                let (store, lock) = open_postgres(
                    settings,
                    &identity_path,
                    self.config.data_dir.join("installation.prepared").is_file(),
                )
                .await
                .map_err(pg_error)?;
                persist_database(&self.config, &choice)?;
                bind_installation(&store, &identity_path)
                    .await
                    .map_err(pg_error)?;
                *database_lock.lock().await = Some(lock);
                *self.prepared_choice.write().await = choice;
                *persistence.write().await = Some(store);
                Ok(())
            }
            _ => Err(validation("已有 SQLite 安装不能切换数据库后端", vec![])),
        }
    }

    pub(crate) async fn complete(
        &self,
        grant: &str,
        input: CompleteInput,
    ) -> Result<Completed, Error> {
        let _guard = self.completion.lock().await;
        self.require_grant(grant, sisyphus_store::database::now_ms())
            .await?;
        validate_account(&input.username, &input.password)?;
        let ready = self.database_ready().await;
        if !ready {
            return Err(validation("请先初始化数据库", vec![]));
        }
        let choice = if input.database_backend.is_none() && input.postgres.is_none() {
            self.prepared_choice.read().await.clone()
        } else {
            self.submitted_database(&input)?
        };
        if ready && *self.prepared_choice.read().await != choice {
            return Err(validation("数据库已就绪，不能切换初始化目标", vec![]));
        }
        let runtime = RuntimePolicy {
            retention_days: input
                .retention_days
                .unwrap_or(RuntimePolicy::default().retention_days),
            log_retention_days: input
                .log_retention_days
                .unwrap_or(RuntimePolicy::default().log_retention_days),
            ..RuntimePolicy::default()
        };
        let issues = runtime.validation_errors();
        if !issues.is_empty() {
            return Err(validation(
                "保留期超出有效范围",
                issues
                    .into_iter()
                    .map(|(path, message)| ValidationIssue {
                        path: path.into(),
                        message: message.into(),
                    })
                    .collect(),
            ));
        }
        let (s3_patch, storage_changed) = self.validate_storage(&input).await?;
        let username = input.username.trim().to_owned();
        let hash = crate::auth::hash_password(&input.password).await;
        let storage_change =
            persist_storage(&self.config, &input, s3_patch.as_ref(), storage_changed)?;

        let restart_required = match (&self.backend, &choice) {
            (Backend::Sqlite(persistence), DatabaseConfig::Sqlite) => {
                if !persistence
                    .create_first_admin_with_policy(&username, &hash, runtime)
                    .await
                    .map_err(storage_error)?
                {
                    return Err(Error::NotFound);
                }
                false
            }
            (Backend::Dynamic { sqlite, .. }, DatabaseConfig::Sqlite) => {
                let persistence = sqlite
                    .read()
                    .await
                    .clone()
                    .ok_or_else(|| validation("请先初始化数据库", vec![]))?;
                if !persistence
                    .create_first_admin_with_policy(&username, &hash, runtime)
                    .await
                    .map_err(storage_error)?
                {
                    return Err(Error::NotFound);
                }
                false
            }
            (Backend::Dynamic { persistence, .. }, DatabaseConfig::Postgres(_)) => {
                let identity_path = self.config.data_dir.join("installation.id");
                let complete_path = self.config.data_dir.join("installation.complete");
                let store = persistence
                    .read()
                    .await
                    .clone()
                    .ok_or_else(|| validation("请先初始化数据库", vec![]))?;
                let installation_id = std::fs::read_to_string(&identity_path)
                    .map_err(|error| internal("read installation id", &error))?;
                if !store
                    .create_first_admin_with_policy(
                        &username,
                        &hash,
                        installation_id.trim(),
                        runtime,
                    )
                    .await
                    .map_err(pg_error)?
                {
                    return Err(Error::NotFound);
                }
                if let Err(error) =
                    crate::database_config::write_private_file_new(&complete_path, b"complete")
                {
                    tracing::warn!(%error, "首次管理员已创建，但本地完成标记写入失败；下次启动将重试");
                }
                false
            }
            (Backend::Sqlite(_), _) => {
                return Err(validation(
                    "已有 SQLite 安装不能通过 Setup 切换数据库后端",
                    vec![],
                ));
            }
            (_, DatabaseConfig::Unselected) => unreachable!(),
        };

        if let Some(change) = storage_change {
            change.commit();
        }

        self.completed.store(true, Ordering::Release);
        if let Some(access) = &self.access {
            access.invalidate();
        }
        Ok(Completed {
            username,
            is_admin: true,
            restart_required,
        })
    }

    fn submitted_database(&self, input: &CompleteInput) -> Result<DatabaseConfig, Error> {
        if matches!(self.backend, Backend::Sqlite(_)) {
            if input
                .database_backend
                .as_deref()
                .is_some_and(|backend| backend != "sqlite")
                || input.postgres.is_some()
            {
                return Err(validation(
                    "已有 SQLite 安装不能通过 Setup 切换数据库后端",
                    vec![],
                ));
            }
            return Ok(DatabaseConfig::Sqlite);
        }
        submitted_database(&self.config, input)
    }

    async fn validate_storage(
        &self,
        input: &CompleteInput,
    ) -> Result<(Option<crate::config::S3File>, bool), Error> {
        validate_storage(&self.backend, &self.config, input).await
    }

    async fn require_grant(&self, grant: &str, now: i64) -> Result<(), Error> {
        if !self.setup_needed().await? {
            return Err(Error::NotFound);
        }
        if self
            .access
            .as_ref()
            .is_some_and(|access| access.authorized(grant, now))
        {
            Ok(())
        } else {
            Err(Error::Unauthorized)
        }
    }
}

fn validate_account(username: &str, password: &str) -> Result<(), Error> {
    let mut issues = Vec::new();
    let username = username.trim();
    if username.is_empty()
        || username.chars().count() > 64
        || !username.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '-')
        })
    {
        issues.push(ValidationIssue {
            path: "username".into(),
            message: "用户名须为 1-64 位字母、数字或 _ . -（trim 后生效）".into(),
        });
    }
    if password.chars().count() < crate::auth::MIN_PASSWORD_LEN {
        issues.push(ValidationIssue {
            path: "password".into(),
            message: format!(
                "密码最小长度 {}（无复杂度规则）",
                crate::auth::MIN_PASSWORD_LEN
            ),
        });
    }
    if issues.is_empty() {
        Ok(())
    } else {
        Err(validation("凭据输入校验失败", issues))
    }
}

fn submitted_database(config: &Config, input: &CompleteInput) -> Result<DatabaseConfig, Error> {
    let current = &config.database;
    let cli = &config.setup_cli.database;
    let env = &config.setup_env.database;
    let saved = read_file(config)?;
    let requested = input
        .database_backend
        .as_deref()
        .or(cli.backend.as_deref())
        .or(env.backend.as_deref())
        .or(saved.database.backend.as_deref())
        .unwrap_or(match current {
            DatabaseConfig::Unselected => "",
            DatabaseConfig::Sqlite => "sqlite",
            DatabaseConfig::Postgres(_) => "postgresql",
        });
    if cli
        .backend
        .as_deref()
        .or(env.backend.as_deref())
        .is_some_and(|fixed| fixed != requested)
    {
        return Err(validation("命令行或环境变量控制的数据库后端为只读", vec![]));
    }
    if matches!(current, DatabaseConfig::Postgres(_)) && requested != "postgresql" {
        return Err(validation(
            "已选择 PostgreSQL，不能通过 Setup 切换后端",
            vec![],
        ));
    }
    if requested == "sqlite" {
        return Ok(DatabaseConfig::Sqlite);
    }
    if requested != "postgresql" {
        return Err(validation("请选择 SQLite 或 PostgreSQL 后端", vec![]));
    }
    let submitted = input.postgres.as_ref();
    let read_only = |present: bool, cli: &Option<String>, env: &Option<String>| {
        present && (cli.is_some() || env.is_some())
    };
    if let Some(submitted) = submitted
        && (read_only(submitted.host.is_some(), &cli.host, &env.host)
            || read_only(submitted.port.is_some(), &cli.port, &env.port)
            || read_only(submitted.database.is_some(), &cli.database, &env.database)
            || read_only(submitted.username.is_some(), &cli.username, &env.username)
            || read_only(submitted.password.is_some(), &cli.password, &env.password)
            || read_only(submitted.tls.is_some(), &cli.tls, &env.tls)
            || read_only(submitted.ca_path.is_some(), &cli.ca_path, &env.ca_path))
    {
        return Err(validation("命令行或环境变量控制的数据库字段为只读", vec![]));
    }
    let previous = read_file(config)?.database.postgres;
    let field = |value: Option<&String>, previous: Option<String>| value.cloned().or(previous);
    let candidate = DatabaseFile {
        backend: Some("postgresql".into()),
        postgres: PostgresFile {
            host: field(
                submitted.and_then(|value| value.host.as_ref()),
                previous.host,
            ),
            port: submitted.and_then(|value| value.port).or(previous.port),
            database: field(
                submitted.and_then(|value| value.database.as_ref()),
                previous.database,
            ),
            username: field(
                submitted.and_then(|value| value.username.as_ref()),
                previous.username,
            ),
            password: field(
                submitted.and_then(|value| value.password.as_ref()),
                previous.password,
            ),
            tls: field(submitted.and_then(|value| value.tls.as_ref()), previous.tls),
            ca_path: submitted
                .and_then(|value| value.ca_path.as_ref())
                .map(PathBuf::from)
                .or(previous.ca_path),
        },
    };
    match crate::database_config::merge(&config.data_dir, cli, env, &candidate)
        .map_err(|error| validation(error.to_string(), vec![]))?
    {
        DatabaseConfig::Postgres(settings) => Ok(DatabaseConfig::Postgres(settings)),
        _ => Err(validation(
            "PostgreSQL 主机、数据库、账号和密码必须填写",
            vec![],
        )),
    }
}

async fn validate_storage(
    backend: &Backend,
    config: &Config,
    input: &CompleteInput,
) -> Result<(Option<crate::config::S3File>, bool), Error> {
    let mut issues = Vec::new();
    if input.build_data_backend.is_some()
        && (config.setup_cli.build_data_backend.is_some()
            || config.setup_env.build_data_backend.is_some()
            || config.setup_cli.log_archive_backend.is_some()
            || config.setup_env.log_archive_backend.is_some())
    {
        issues.push(ValidationIssue {
            path: "build_data_backend".into(),
            message: "该值由命令行或环境变量控制，只读且不能由 Setup 覆盖".into(),
        });
    }

    let mut file = read_file(config)?;
    if let Some(backend) = &input.build_data_backend {
        file.storage.build_data_backend = Some(backend.clone());
        file.storage.log_archive_backend = None;
    }
    let mut patch = None;
    if let Some(input) = &input.s3 {
        let mut submitted = crate::config::S3File::default();
        let mut candidate = file.storage.s3.clone().unwrap_or_default();
        macro_rules! text_field {
            ($field:ident, $override:ident) => {
                if let Some(value) = &input.$field {
                    if config.setup_cli.$override.is_some() || config.setup_env.$override.is_some() {
                        issues.push(ValidationIssue { path: concat!("s3.", stringify!($field)).into(), message: "该值由命令行或环境变量控制，只读且不能由 Setup 覆盖".into() });
                    } else {
                        submitted.$field = Some(value.clone());
                        candidate.$field = Some(value.clone());
                    }
                }
            };
        }
        text_field!(endpoint, s3_endpoint);
        text_field!(region, s3_region);
        text_field!(bucket, s3_bucket);
        text_field!(prefix, s3_prefix);
        text_field!(access_key_id, s3_access_key_id);
        text_field!(secret_access_key, s3_secret_access_key);
        if let Some(value) = input.path_style {
            if config.setup_cli.s3_path_style.is_some() || config.setup_env.s3_path_style.is_some()
            {
                issues.push(ValidationIssue {
                    path: "s3.path_style".into(),
                    message: "该值由命令行或环境变量控制，只读且不能由 Setup 覆盖".into(),
                });
            } else {
                submitted.path_style = Some(value);
                candidate.path_style = Some(value);
            }
        }
        if let Some(value) = &input.ca_path {
            if config.setup_cli.s3_ca_path.is_some() || config.setup_env.s3_ca_path.is_some() {
                issues.push(ValidationIssue {
                    path: "s3.ca_path".into(),
                    message: "该值由命令行或环境变量控制，只读且不能由 Setup 覆盖".into(),
                });
            } else {
                submitted.ca_path = Some(value.into());
                candidate.ca_path = if value.trim().is_empty() {
                    None
                } else {
                    Some(value.into())
                };
            }
        }
        file.storage.s3 = Some(candidate);
        patch = Some(submitted);
    }
    if !issues.is_empty() {
        return Err(validation("Setup 设置包含非法或只读字段", issues));
    }

    let merged = crate::config::merge(
        crate::directories::Directories {
            config: config.config_dir.clone(),
            data: config.data_dir.clone(),
            config_source: config.config_dir_source,
            data_source: config.data_dir_source,
        },
        &config.setup_cli,
        &config.setup_env,
        &file,
    )
    .map_err(|error| validation(format!("存储配置校验失败：{error}"), vec![]))?;
    if input.s3.is_some() && merged.s3.is_none() {
        return Err(validation("S3 必填字段未配置", vec![]));
    }
    if let Some(s3) = merged.s3.as_ref() {
        let client = S3Client::new(s3)
            .map_err(|_| validation("S3 后端不可用，请检查配置和 CA 文件", vec![]))?;
        client
            .head_bucket()
            .await
            .map_err(|_| validation("S3 后端不可用，请检查连接、凭据和 bucket", vec![]))?;
        if let Backend::Sqlite(persistence) = backend {
            let identity = S3BackendIdentity::from_config(s3);
            if persistence
                .s3_identity_conflicts(&identity)
                .await
                .map_err(storage_error)?
            {
                return Err(validation("S3 后端身份与已有对象引用不一致", vec![]));
            }
        }
    }
    let changed = input.build_data_backend.is_some() || patch.is_some();
    Ok((patch, changed))
}

fn persist_storage(
    config: &Config,
    input: &CompleteInput,
    s3: Option<&crate::config::S3File>,
    changed: bool,
) -> Result<Option<StorageChange>, Error> {
    if changed {
        let path = config.config_dir.join(crate::config::CONFIG_FILE_NAME);
        let backup = config.config_dir.join("config.setup-backup.toml");
        let original =
            std::fs::read(&path).map_err(|error| internal("read setup storage", &error))?;
        crate::database_config::write_private_file_new(&backup, &original)
            .map_err(|error| internal("stage setup storage", &error))?;
        let change = StorageChange {
            path,
            backup,
            committed: false,
        };
        crate::config::persist_setup_settings(
            &config.config_dir.join(crate::config::CONFIG_FILE_NAME),
            input.build_data_backend.as_deref(),
            s3,
        )
        .map_err(|error| internal("persist setup storage", &error))?;
        return Ok(Some(change));
    }
    Ok(None)
}

// Advanced settings still use the local config until #215 moves them
// into instance_settings. Keep failed completion and interrupted transactions
// from leaving those settings behind in the meantime.
struct StorageChange {
    path: PathBuf,
    backup: PathBuf,
    committed: bool,
}

impl StorageChange {
    fn commit(mut self) {
        self.committed = true;
        if let Err(error) = std::fs::remove_file(&self.backup) {
            tracing::warn!(%error, "Setup 设置备份清理失败，将在下次启动重试");
        }
    }
}

impl Drop for StorageChange {
    fn drop(&mut self) {
        if !self.committed
            && let Err(error) = crate::config::atomic_replace_config(&self.backup, &self.path)
        {
            tracing::error!(%error, "Setup 设置回滚失败，将在下次启动恢复");
        }
    }
}

pub(crate) fn recover_storage(config: &Config, setup_needed: bool) -> Result<Config, PgError> {
    let backup = config.config_dir.join("config.setup-backup.toml");
    if !backup.is_file() {
        return Ok(config.clone());
    }
    if setup_needed {
        crate::config::atomic_replace_config(
            &backup,
            &config.config_dir.join(crate::config::CONFIG_FILE_NAME),
        )
        .map_err(PgError::Io)?;
    } else {
        std::fs::remove_file(&backup).map_err(PgError::Io)?;
    }
    Config::load(
        crate::directories::Directories {
            config: config.config_dir.clone(),
            data: config.data_dir.clone(),
            config_source: config.config_dir_source,
            data_source: config.data_dir_source,
        },
        config.setup_cli.clone(),
        config.setup_env.clone(),
    )
    .map_err(|e| PgError::Query(e.to_string()))
}

fn persist_database(config: &Config, choice: &DatabaseConfig) -> Result<(), Error> {
    crate::database_config::persist(
        &config.config_dir.join(crate::config::CONFIG_FILE_NAME),
        choice,
        &config.setup_cli.database,
        &config.setup_env.database,
    )
    .map_err(|error| internal("persist database settings", &error))
}

fn connection(settings: &PostgresSettings) -> Connection {
    Connection {
        host: settings.host.clone(),
        port: settings.port,
        database: settings.database.clone(),
        username: settings.username.clone(),
        password: settings.password.clone(),
        verify_tls: matches!(settings.tls, PostgresTls::VerifyFull),
        ca_path: settings.ca_path.clone(),
    }
}

async fn open_postgres(
    settings: &PostgresSettings,
    identity: &Path,
    completed: bool,
) -> Result<(PostgresStore, InstanceLock), PgError> {
    let database =
        sisyphus_storage::database::PostgresDatabase::connect(&connection(settings)).await?;
    PostgresStore::from_database_with_lock(database, identity, completed).await
}

pub(crate) async fn bind_installation(
    store: &PostgresStore,
    identity: &Path,
) -> Result<(), PgError> {
    if !identity.is_file() {
        crate::database_config::write_private_file_new(
            identity,
            crate::auth::generate_session_id().as_bytes(),
        )
        .map_err(PgError::Io)?;
    }
    let id = std::fs::read_to_string(identity).map_err(PgError::Io)?;
    store.bind_installation(id.trim()).await?;
    let prepared = identity.with_file_name("installation.prepared");
    if !prepared.is_file() {
        crate::database_config::write_private_file_new(&prepared, b"prepared")
            .map_err(PgError::Io)?;
    }
    Ok(())
}

fn pg_error(error: PgError) -> Error {
    match error {
        PgError::Connect(_) => validation(
            "PostgreSQL 连接失败；请检查地址、账号、密码和 TLS 证书",
            vec![],
        ),
        PgError::Privilege(_) => validation(
            "PostgreSQL 需要非超级用户的专用应用账号，且该账号须拥有 public schema 建表权限",
            vec![],
        ),
        PgError::Migration(_) => validation(
            "PostgreSQL schema 迁移失败；请检查应用账号权限后重试",
            vec![],
        ),
        PgError::Identity(_) => {
            Error::Conflict("目标 PostgreSQL 数据库与本地安装身份不匹配".into())
        }
        PgError::Io(_) | PgError::Query(_) => internal("postgres storage", &error),
    }
}

fn storage_error(error: sisyphus_store::database::StoreError) -> Error {
    tracing::error!(%error, "Setup 持久化失败");
    Error::Storage
}

fn validation(message: impl Into<String>, issues: Vec<ValidationIssue>) -> Error {
    Error::Validation {
        message: message.into(),
        issues,
    }
}

fn internal(context: &str, error: &dyn std::fmt::Display) -> Error {
    tracing::error!(%error, context, "Setup 应用能力失败");
    Error::Storage
}

fn read_file(config: &Config) -> Result<FileConfig, Error> {
    let path = config.config_dir.join(crate::config::CONFIG_FILE_NAME);
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(FileConfig::default());
        }
        Err(error) => {
            tracing::error!(%error, "Setup 配置读取失败");
            return Err(Error::Storage);
        }
    };
    crate::config::parse_toml(&text).map_err(|_| Error::Validation {
        message: "当前配置文件无法解析".into(),
        issues: vec![],
    })
}

fn source(cli: bool, env: bool, file: bool) -> ConfigSource {
    if cli {
        ConfigSource::Cli
    } else if env {
        ConfigSource::Environment
    } else if file {
        ConfigSource::File
    } else {
        ConfigSource::Default
    }
}

fn editable(source: ConfigSource) -> bool {
    matches!(source, ConfigSource::File | ConfigSource::Default)
}

fn value<T>(item: T, source: ConfigSource) -> Value<T> {
    Value {
        value: item,
        source,
        editable: editable(source),
    }
}

fn field<T>(item: T, cli: bool, env: bool, file: bool) -> Value<T> {
    value(item, source(cli, env, file))
}

fn database_view(config: &Config, file: &FileConfig) -> DatabaseView {
    let cli = &config.setup_cli.database;
    let env = &config.setup_env.database;
    let saved = &file.database;
    let pick = |cli: &Option<String>, env: &Option<String>, file: Option<&str>| {
        cli.as_deref()
            .or(env.as_deref())
            .or(file)
            .unwrap_or_default()
            .to_owned()
    };
    let backend = match &config.database {
        DatabaseConfig::Unselected => cli
            .backend
            .as_deref()
            .or(env.backend.as_deref())
            .or(saved.backend.as_deref())
            .unwrap_or("unselected"),
        DatabaseConfig::Sqlite => "sqlite",
        DatabaseConfig::Postgres(_) => "postgresql",
    };
    let backend_source = source(
        cli.backend.is_some(),
        env.backend.is_some(),
        saved.backend.is_some(),
    );
    let current = match &config.database {
        DatabaseConfig::Postgres(value) => Some(value),
        _ => None,
    };
    let postgres = &saved.postgres;
    let tls = current
        .map(|value| match value.tls {
            PostgresTls::VerifyFull => "verify-full".to_owned(),
            PostgresTls::Disable => "disable".to_owned(),
        })
        .unwrap_or_else(|| {
            let value = pick(&cli.tls, &env.tls, postgres.tls.as_deref());
            if value.is_empty() {
                "verify-full".into()
            } else {
                value
            }
        });
    DatabaseView {
        backend: Value {
            value: backend.into(),
            source: backend_source,
            editable: matches!(config.database, DatabaseConfig::Unselected)
                && cli.backend.is_none()
                && env.backend.is_none(),
        },
        postgres: PostgresView {
            host: field(
                current
                    .map(|value| value.host.clone())
                    .unwrap_or_else(|| pick(&cli.host, &env.host, postgres.host.as_deref())),
                cli.host.is_some(),
                env.host.is_some(),
                postgres.host.is_some(),
            ),
            port: field(
                current.map(|value| value.port).unwrap_or_else(|| {
                    cli.port
                        .as_deref()
                        .or(env.port.as_deref())
                        .and_then(|value| value.parse().ok())
                        .or(postgres.port)
                        .unwrap_or(5432)
                }),
                cli.port.is_some(),
                env.port.is_some(),
                postgres.port.is_some(),
            ),
            database: field(
                current
                    .map(|value| value.database.clone())
                    .unwrap_or_else(|| {
                        pick(&cli.database, &env.database, postgres.database.as_deref())
                    }),
                cli.database.is_some(),
                env.database.is_some(),
                postgres.database.is_some(),
            ),
            username: field(
                current
                    .map(|value| value.username.clone())
                    .unwrap_or_else(|| {
                        pick(&cli.username, &env.username, postgres.username.as_deref())
                    }),
                cli.username.is_some(),
                env.username.is_some(),
                postgres.username.is_some(),
            ),
            password: Secret {
                configured: cli.password.is_some()
                    || env.password.is_some()
                    || postgres.password.is_some(),
                source: source(
                    cli.password.is_some(),
                    env.password.is_some(),
                    postgres.password.is_some(),
                ),
                editable: cli.password.is_none() && env.password.is_none(),
            },
            tls: field(
                tls,
                cli.tls.is_some(),
                env.tls.is_some(),
                postgres.tls.is_some(),
            ),
            ca_path: field(
                current
                    .and_then(|value| value.ca_path.as_ref())
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| {
                        pick(
                            &cli.ca_path,
                            &env.ca_path,
                            postgres.ca_path.as_ref().and_then(|path| path.to_str()),
                        )
                    }),
                cli.ca_path.is_some(),
                env.ca_path.is_some(),
                postgres.ca_path.is_some(),
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sqlite_application_validates_and_claims_setup_once() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/.test-temp");
        std::fs::create_dir_all(&root).expect("test root");
        let dir = crate::test_tempdir::tempdir_in(root).expect("data dir");
        let persistence = SqliteStore::open(dir.path()).await.expect("open");
        let config = Config::load(
            crate::directories::Directories {
                config: dir.path().to_path_buf(),
                data: dir.path().to_path_buf(),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            Default::default(),
            Default::default(),
        )
        .expect("config");
        assert!(matches!(config.database, DatabaseConfig::Unselected));
        let access = SetupAccess::new();
        let token = access.take_startup_token().expect("setup token");
        let application = Application::sqlite(
            persistence.clone(),
            Some(access),
            config,
            Arc::new(tokio::sync::Mutex::new(())),
            true,
        );
        let VerifyResult::Granted(grant) = application
            .verify(
                &token,
                IpAddr::from([127, 0, 0, 1]),
                sisyphus_store::database::now_ms(),
            )
            .await
            .expect("verify")
        else {
            panic!("valid token must grant access");
        };

        let invalid = application
            .complete(
                &grant,
                CompleteInput {
                    username: " ".into(),
                    password: "short".into(),
                    database_backend: None,
                    postgres: None,
                    retention_days: None,
                    log_retention_days: None,
                    build_data_backend: None,
                    s3: None,
                },
            )
            .await
            .expect_err("invalid account");
        assert!(matches!(invalid, Error::Validation { issues, .. } if issues.len() == 2));

        let completed = application
            .complete(
                &grant,
                CompleteInput {
                    username: " owner ".into(),
                    password: "owner-password".into(),
                    database_backend: None,
                    postgres: None,
                    retention_days: None,
                    log_retention_days: None,
                    build_data_backend: None,
                    s3: None,
                },
            )
            .await
            .expect("complete");
        assert_eq!(completed.username, "owner");
        assert!(!application.setup_needed().await.expect("status"));
        assert!(matches!(
            application
                .complete(
                    &grant,
                    CompleteInput {
                        username: "second".into(),
                        password: "second-password".into(),
                        database_backend: None,
                        postgres: None,
                        retention_days: None,
                        log_retention_days: None,
                        build_data_backend: None,
                        s3: None,
                    },
                )
                .await,
            Err(Error::NotFound)
        ));
    }
}
