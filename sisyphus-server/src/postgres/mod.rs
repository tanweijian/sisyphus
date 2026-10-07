//! Setup-only and PostgreSQL runtime.
//!
//! The PostgreSQL runtime includes management, execution, object metadata,
//! logs, and retention cleanup. An unselected installation never opens a
//! SQLite database merely to present Setup.

use sisyphus_store::object_store::S3BackendIdentity;
use std::{net::SocketAddr, sync::Arc};

use axum::Router;
use sisyphus_store::{PostgresStore, security::postgres_auth::PostgresAuth};
use sisyphus_store::{
    object_store::S3Client,
    postgres::{Connection, InstanceLock, PgError},
};

use crate::agents::Application as AgentApplication;
use crate::config::Config;
use crate::config::WEB_DIR;
use crate::database_config::DatabaseConfig;
use crate::database_config::PostgresSettings;
use crate::database_config::PostgresTls;
use crate::identity::Application as IdentityApplication;
use crate::management::Application as ManagementApplication;
use crate::objects::Application as ObjectApplication;
use crate::setup::Application as SetupApplication;
use crate::setup_access::SetupAccess;
use sisyphus_store::database::now_ms;

pub(crate) mod engine;
mod grpc;
mod maintenance;
mod trigger;

const INSTALLATION_ID_FILE: &str = "installation.id";
const INSTALLATION_COMPLETE_FILE: &str = "installation.complete";

async fn open_persistence(
    connection: &Connection,
    identity: &std::path::Path,
    completed: bool,
    config: &Config,
) -> Result<(PostgresStore, InstanceLock), PgError> {
    let database = sisyphus_storage::database::PostgresDatabase::connect(connection).await?;
    let (store, lock) =
        PostgresStore::from_database_with_lock(database, identity, completed).await?;
    if store.setup_needed().await? {
        PostgresStore::probe(connection).await?;
    }
    ensure_master_key(config).map_err(|e| PgError::Query(e.to_string()))?;
    crate::setup::bind_installation(&store, identity).await?;
    Ok((store, lock))
}

#[derive(Clone)]
struct ActivatedSqlite {
    server: crate::Server,
    router: Router,
    config: Arc<Config>,
}

#[derive(Clone)]
struct ActivatedPostgres {
    runtime: Runtime,
    router: Router,
}

#[derive(Clone)]
struct Runtime {
    config: Arc<Config>,
    persistence: Arc<tokio::sync::RwLock<Option<PostgresStore>>>,
    database_lock: Arc<tokio::sync::Mutex<Option<InstanceLock>>>,
    setup_app: SetupApplication,
    sqlite: Arc<tokio::sync::RwLock<Option<sisyphus_store::SqliteStore>>>,
    sqlite_server: Arc<tokio::sync::OnceCell<ActivatedSqlite>>,
    postgres_server: Arc<tokio::sync::OnceCell<ActivatedPostgres>>,
    identity_app: IdentityApplication,
    effective_settings: sisyphus_store::instance_settings::InstanceSettings,
    effective_artifact_transfer: crate::config::ArtifactTransferLimits,
    management_app: ManagementApplication,
    agent_app: AgentApplication,
    sessions: grpc::PgSessions,
    s3: Option<Arc<S3Client>>,
    object_app: ObjectApplication,
    bus: crate::events::EventBus,
}

pub(super) fn auth_store(store: &PostgresStore) -> PostgresAuth {
    store.auth()
}

impl Runtime {
    fn spawn_notifier<S: crate::notify::MailSender + 'static>(
        &self,
        sender: S,
    ) -> tokio::task::JoinHandle<()> {
        crate::notify::spawn_notifier(
            self.bus.clone(),
            crate::notify::Notifier::postgres(self.persistence.clone()),
            sender,
        )
    }
    fn http_state(&self) -> crate::api::AppState {
        crate::metrics::install();
        crate::api::AppState {
            setup_app: self.setup_app.clone(),
            identity_app: self.identity_app.clone(),
            management_app: self.management_app.clone(),
            agent_app: self.agent_app.clone(),
            pat_app: crate::pat::Application::postgres(self.persistence.clone()),
            execution_app: crate::execution::Application::postgres(
                self.persistence.clone(),
                self.config.master_key_path.clone(),
                self.config.build_data_backend,
                self.effective_settings.runtime.poll_interval_minutes,
                self.management_app.clone(),
                self.bus.clone(),
            ),
            transfer_app: crate::transfer::Application::postgres(
                self.persistence.clone(),
                Arc::new(self.sessions.clone()),
                self.bus.clone(),
                crate::transfer::Settings {
                    data_dir: self.config.data_dir.clone(),
                    retention_days: self.effective_settings.runtime.retention_days,
                    s3: self.s3.clone(),
                    backend: self.config.build_data_backend,
                    limits: self.effective_artifact_transfer,
                    management: self.management_app.clone(),
                },
            ),
            metrics_auth: self.effective_settings.metrics_auth,
        }
    }

    async fn new(config: Config) -> Result<Self, PgError> {
        let identity_path = config.data_dir.join(INSTALLATION_ID_FILE);
        let complete_path = config.data_dir.join(INSTALLATION_COMPLETE_FILE);
        let mut database_lock = None;
        let persistence = match &config.database {
            DatabaseConfig::Postgres(settings) => {
                match open_persistence(
                    &settings.into(),
                    &identity_path,
                    complete_path.is_file()
                        || config.data_dir.join("installation.prepared").is_file(),
                    &config,
                )
                .await
                {
                    Ok((persistence, lock)) => {
                        database_lock = Some(lock);
                        Some(persistence)
                    }
                    Err(
                        error @ (PgError::Connect(_)
                        | PgError::Privilege(_)
                        | PgError::Migration(_)),
                    ) if !complete_path.is_file() => {
                        tracing::warn!(%error, "PostgreSQL 尚未就绪，Setup 可修正配置并重试");
                        None
                    }
                    Err(error) => return Err(error),
                }
            }
            _ => None,
        };
        if let Some(store) = &persistence {
            store
                .execution()
                .pin_legacy_data_backends()
                .await
                .map_err(|error| PgError::Query(format!("旧构建存储后端固定失败：{error}")))?;
        }
        let sqlite = if matches!(config.database, DatabaseConfig::Sqlite) {
            Some(
                sisyphus_store::SqliteStore::open(&config.data_dir)
                    .await
                    .map_err(|error| PgError::Query(error.to_string()))?,
            )
        } else {
            None
        };
        let setup_needed = match (&sqlite, &persistence) {
            (Some(store), _) => store
                .setup_needed()
                .await
                .map_err(|e| PgError::Query(e.to_string()))?,
            (_, Some(store)) => store.setup_needed().await?,
            _ => true,
        };
        let config = crate::setup::recover_storage(&config, setup_needed)?;
        Self::assemble(
            config,
            persistence,
            sqlite,
            Arc::new(tokio::sync::Mutex::new(database_lock)),
            grpc::PgSessions::default(),
            crate::events::EventBus::new(),
        )
        .await
    }

    async fn assemble(
        mut config: Config,
        persistence: Option<PostgresStore>,
        sqlite: Option<sisyphus_store::SqliteStore>,
        database_lock: Arc<tokio::sync::Mutex<Option<InstanceLock>>>,
        sessions: grpc::PgSessions,
        bus: crate::events::EventBus,
    ) -> Result<Self, PgError> {
        let complete_path = config.data_dir.join(INSTALLATION_COMPLETE_FILE);
        let setup_needed = if let Some(store) = &sqlite {
            store
                .setup_needed()
                .await
                .map_err(|error| PgError::Query(error.to_string()))?
        } else {
            match &persistence {
                Some(persistence) => persistence.setup_needed().await?,
                None => true,
            }
        };
        // SQLite validates the local master key before assembling the normal
        // service surface. Keep PostgreSQL startup fail-fast as well: a
        // missing or corrupt key must stop the instance before it can accept
        // requests that would later fail while reading or writing secrets.
        if sqlite.is_some() || (persistence.is_some() && !setup_needed) {
            ensure_master_key(&config).map_err(|error| match error {
                crate::security::SecretsError::Io(error) => PgError::Io(error),
                error => PgError::Query(format!("主密钥初始化失败：{error}")),
            })?;
        }
        if persistence.is_some() && !setup_needed && !complete_path.is_file() {
            crate::database_config::write_private_file_new(&complete_path, b"complete")
                .map_err(PgError::Io)?;
        }
        let postgres = persistence.clone();
        let effective_storage = if let Some(store) = &postgres {
            crate::build_storage::load(&mut config, &store.instance_settings())
                .await
                .map_err(PgError::Query)?
        } else {
            crate::build_storage::default_storage()
        };
        let effective_settings = match &persistence {
            Some(store) => store
                .instance_settings()
                .get()
                .await
                .map_err(|e| PgError::Query(e.to_string()))?,
            None => sisyphus_store::instance_settings::InstanceSettings::default(),
        };
        let effective_artifact_transfer = match &persistence {
            Some(store) => store
                .instance_settings()
                .get_artifact_transfer()
                .await
                .map_err(|e| PgError::Query(e.to_string()))?,
            None => crate::config::ArtifactTransferLimits::default(),
        };
        let s3 = if let (Some(store), Some(configured)) = (&postgres, &config.s3) {
            let client = S3Client::new(configured).map_err(|e| PgError::Query(e.to_string()))?;
            client
                .head_bucket()
                .await
                .map_err(|e| PgError::Query(e.to_string()))?;
            store
                .s3_identity()
                .ensure_compatible(&S3BackendIdentity::from_config(configured))
                .await
                .map_err(|e| PgError::Query(e.to_string()))?;
            Some(Arc::new(client))
        } else {
            None
        };
        let setup_access = setup_needed.then(SetupAccess::new);
        let persistence = Arc::new(tokio::sync::RwLock::new(persistence));
        let completion = Arc::new(tokio::sync::Mutex::new(()));
        let config = Arc::new(config);
        let sqlite = Arc::new(tokio::sync::RwLock::new(sqlite));
        let setup_app = SetupApplication::dynamic(
            persistence.clone(),
            sqlite.clone(),
            database_lock.clone(),
            setup_access.clone(),
            config.clone(),
            completion.clone(),
            setup_needed,
        );
        let identity_app = IdentityApplication::postgres(
            persistence.clone(),
            config.master_key_path.clone(),
            effective_settings,
            s3.clone(),
        )
        .with_storage(effective_storage, config.data_dir.clone())
        .with_artifact_transfer(effective_artifact_transfer);
        let management_app =
            ManagementApplication::postgres(persistence.clone(), config.master_key_path.clone());
        let agent_app = AgentApplication::postgres(
            persistence.clone(),
            config.data_dir.join(crate::config::UPGRADE_PACKAGES_DIR),
            Arc::new(sessions.clone()),
        );
        Ok(Self {
            config: config.clone(),
            persistence: persistence.clone(),
            database_lock,
            setup_app,
            sqlite,
            sqlite_server: Arc::new(tokio::sync::OnceCell::new()),
            postgres_server: Arc::new(tokio::sync::OnceCell::new()),
            identity_app,
            effective_settings,
            management_app,
            effective_artifact_transfer,
            agent_app,
            sessions,
            bus,
            s3,
            object_app: ObjectApplication::postgres(
                persistence.clone(),
                effective_settings.runtime.retention_days,
            ),
        })
    }

    async fn activated_sqlite(&self) -> Result<Option<ActivatedSqlite>, PgError> {
        if let Some(active) = self.sqlite_server.get() {
            return Ok(Some(active.clone()));
        }
        let Some(store) = self.sqlite.read().await.clone() else {
            return Ok(None);
        };
        if store
            .setup_needed()
            .await
            .map_err(|e| PgError::Query(e.to_string()))?
        {
            return Ok(None);
        }
        let server = self
            .sqlite_server
            .get_or_try_init(|| async {
                let config = self.reload_config()?;
                let key = crate::security::ensure_master_key(&config.master_key_path)
                    .map_err(|e| PgError::Query(e.to_string()))?;
                let server = crate::Server::from_config(store, &config, key)
                    .await
                    .map_err(|e| PgError::Query(e.to_string()))?;
                let server = if server.s3.is_none() && self.s3.is_some() {
                    server
                        .with_s3(self.s3.as_deref().cloned())
                        .with_log_archive_backend(crate::config::BuildDataBackend::Local)
                } else {
                    server
                };
                let router = crate::api::router(server.http_state(), config.data_dir.join(WEB_DIR));
                Ok::<_, PgError>(ActivatedSqlite {
                    server,
                    router,
                    config: Arc::new(config),
                })
            })
            .await?;
        Ok(Some(server.clone()))
    }

    async fn activated_postgres(&self) -> Result<Option<ActivatedPostgres>, PgError> {
        if let Some(active) = self.postgres_server.get() {
            return Ok(Some(active.clone()));
        }
        let Some(store) = self.persistence.read().await.clone() else {
            return Ok(None);
        };
        if store.setup_needed().await? {
            return Ok(None);
        }
        let active = self
            .postgres_server
            .get_or_try_init(|| async {
                // Reuse the prepared pool and lock, but assemble services using the
                // settings saved by Setup. REST and gRPC share this one activation.
                let config = self.reload_config()?;
                let mut runtime = Self::assemble(
                    config,
                    Some(store),
                    None,
                    self.database_lock.clone(),
                    self.sessions.clone(),
                    self.bus.clone(),
                )
                .await?;
                if runtime.s3.is_none() && self.s3.is_some() {
                    runtime.s3 = self.s3.clone();
                    runtime.identity_app = runtime.identity_app.clone().with_s3(self.s3.clone());
                }
                let router =
                    crate::api::router(runtime.http_state(), runtime.config.data_dir.join(WEB_DIR));
                Ok::<_, PgError>(ActivatedPostgres { runtime, router })
            })
            .await?;
        Ok(Some(active.clone()))
    }

    fn reload_config(&self) -> Result<Config, PgError> {
        Config::load(
            crate::directories::Directories {
                config: self.config.config_dir.clone(),
                data: self.config.data_dir.clone(),
                config_source: self.config.config_dir_source,
                data_source: self.config.data_dir_source,
            },
            self.config.setup_cli.clone(),
            self.config.setup_env.clone(),
        )
        .map_err(|e| PgError::Query(e.to_string()))
    }

    #[cfg(test)]
    async fn setup_needed(&self) -> Result<bool, crate::setup::Error> {
        self.setup_app.setup_needed().await
    }
}

fn ensure_master_key(config: &Config) -> Result<(), crate::security::SecretsError> {
    crate::security::ensure_master_key(&config.master_key_path).map(|_| ())
}

impl From<&PostgresSettings> for Connection {
    fn from(settings: &PostgresSettings) -> Self {
        Self {
            host: settings.host.clone(),
            port: settings.port,
            database: settings.database.clone(),
            username: settings.username.clone(),
            password: settings.password.clone(),
            verify_tls: matches!(settings.tls, PostgresTls::VerifyFull),
            ca_path: settings.ca_path.clone(),
        }
    }
}

async fn dispatch_runtime(
    axum::extract::State(runtime): axum::extract::State<Runtime>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    use tower::ServiceExt;
    match runtime.activated_sqlite().await {
        Ok(Some(active)) => active.router.oneshot(request).await.unwrap(),
        Ok(None) => {
            match runtime.activated_postgres().await {
                Ok(Some(active)) => return active.router.oneshot(request).await.unwrap(),
                Ok(None) => {}
                Err(error) => {
                    return crate::api::error::ApiError::internal("PostgreSQL activation", &error)
                        .into_response();
                }
            }
            next.run(request).await
        }
        Err(error) => {
            crate::api::error::ApiError::internal("SQLite activation", &error).into_response()
        }
    }
}

async fn isolate_setup(
    axum::extract::State(runtime): axum::extract::State<Runtime>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let path = request.uri().path();
    if runtime.setup_app.setup_needed().await.unwrap_or(true)
        && (path.starts_with("/api/") || path == "/metrics")
        && !path.starts_with("/api/v1/auth/setup")
        && request
            .extensions()
            .get::<axum::extract::MatchedPath>()
            .is_some()
    {
        return crate::api::error::ApiError::unauthorized().into_response();
    }
    next.run(request).await
}

fn runtime_router(runtime: Runtime, web_dir: std::path::PathBuf) -> Router {
    let setup_router = crate::api::router(runtime.http_state(), web_dir).layer(
        axum::middleware::from_fn_with_state(runtime.clone(), isolate_setup),
    );
    // Select a Router before path extraction. Redispatching from a route layer
    // would append the same path parameters twice to the request extensions.
    Router::new()
        .fallback_service(setup_router)
        .layer(axum::middleware::from_fn_with_state(
            runtime,
            dispatch_runtime,
        ))
}

/// Run Setup before selection, then activate the selected business runtime.
pub async fn serve(config: Config) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let addr: SocketAddr = config.rest_addr.parse()?;
    let web_dir = config.data_dir.join(WEB_DIR);
    let runtime = Runtime::new(config).await?;
    if let Some(token) = runtime.setup_app.take_startup_token() {
        eprintln!("\nSisyphus Setup Token (本次启动有效): {token}\n");
    }
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let grpc_addr: SocketAddr = runtime.config.grpc_addr.parse()?;
    let grpc_listener = tokio::net::TcpListener::bind(grpc_addr).await?;
    let sessions = runtime.sessions.clone();
    runtime.spawn_notifier(crate::notify::SmtpSender::from_path(
        runtime.config.master_key_path.clone(),
    ));
    let rest = axum::serve(
        listener,
        runtime_router(runtime.clone(), web_dir)
            .into_make_service_with_connect_info::<SocketAddr>(),
    );
    let grpc = async move {
        loop {
            if let Some(active) = runtime.activated_sqlite().await? {
                return active
                    .server
                    .serve_grpc((*active.config).clone(), grpc_listener)
                    .await
                    .map_err(|error| PgError::Query(error.to_string()));
            }
            if let Some(active) = runtime.activated_postgres().await? {
                let runtime = active.runtime;
                tokio::spawn(grpc::scheduler_loop(runtime.clone(), sessions.clone()));
                tokio::spawn(trigger::run(runtime.clone()));
                tokio::spawn(maintenance::run(runtime.clone()));
                let retention_runtime = runtime.clone();
                tokio::spawn(async move {
                    let mut ticker = tokio::time::interval(
                        sisyphus_store::maintenance::postgres_cleanup::CLEANUP_INTERVAL,
                    );
                    loop {
                        ticker.tick().await;
                        let Some(persistence) = retention_runtime.persistence.read().await.clone()
                        else {
                            continue;
                        };
                        if let Err(error) = persistence
                            .sweep_cleanup(
                                &retention_runtime.config.data_dir.join("artifacts"),
                                now_ms(),
                                retention_runtime.effective_settings.runtime.retention_days,
                                retention_runtime
                                    .effective_settings
                                    .runtime
                                    .log_retention_days,
                                retention_runtime.s3.as_deref(),
                            )
                            .await
                        {
                            tracing::warn!(%error, "PostgreSQL 保留清理失败");
                        }
                    }
                });
                return tonic::transport::Server::builder()
                    .add_service(grpc::PgAgentChannel::service(runtime, sessions))
                    .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(
                        grpc_listener,
                    ))
                    .await
                    .map_err(|error| PgError::Query(error.to_string()));
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    };
    let result: Result<(), Box<dyn std::error::Error + Send + Sync>> = tokio::select! {
        result = rest => result.map_err(Into::into),
        result = grpc => result.map_err(Into::into),
    };
    result?;
    Ok(())
}

/// Build the PostgreSQL REST composition root for in-process contract tests.
///
/// The production binary calls [`serve`] and keeps the runtime alive alongside
/// the gRPC service. Contract tests only need the fully composed HTTP router;
/// Axum owns the cloned runtime state after this function returns, so no socket
/// or background server task is required. The setup token is returned before
/// the runtime is moved into the router because it is intentionally one-shot.
#[doc(hidden)]
pub async fn test_router(config: Config) -> Result<(Router, Option<String>), PgError> {
    test_router_with_s3(config, None).await
}

/// Compose the production mail subscription with a test-owned sender and task.
#[doc(hidden)]
pub async fn test_router_with_mail_sender<S: crate::notify::MailSender + 'static>(
    config: Config,
    sender: S,
) -> Result<(Router, tokio::task::JoinHandle<()>), PgError> {
    let runtime = Runtime::new(config).await?;
    if let Some(active) = runtime.activated_sqlite().await? {
        let task = crate::notify::spawn_notifier(
            active.server.event_bus(),
            active.server.notifier(),
            sender,
        );
        return Ok((active.router, task));
    }
    let task = runtime.spawn_notifier(sender);
    let web_dir = runtime.config.data_dir.join(WEB_DIR);
    Ok((runtime_router(runtime, web_dir), task))
}

/// Build the PostgreSQL REST composition root with a caller-provided S3 client.
///
/// Contract tests use this to inspect the configured, redacted S3 view without
/// making startup perform a real bucket probe.
#[doc(hidden)]
pub async fn test_router_with_s3(
    config: Config,
    s3: Option<S3Client>,
) -> Result<(Router, Option<String>), PgError> {
    let mut runtime = Runtime::new(config).await?;
    if let Some(s3) = s3 {
        let s3 = Arc::new(s3);
        runtime.s3 = Some(s3.clone());
        runtime.identity_app = runtime.identity_app.clone().with_s3(Some(s3));
    }
    let setup_token = runtime.setup_app.take_startup_token();
    let web_dir = runtime.config.data_dir.join(WEB_DIR);
    Ok((runtime_router(runtime, web_dir), setup_token))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::ConnectInfo,
        http::{HeaderMap, StatusCode, header},
        response::Response,
    };
    use serde_json::{Value, json};
    use std::path::PathBuf;

    fn sample_pipeline() -> sisyphus_model::pipeline::Pipeline {
        use sisyphus_model::pipeline::{Job, Pipeline, Shell, Stage, Step};
        Pipeline {
            name: "build".into(),
            parameters: vec![],
            env: vec![],
            notification: None,
            stages: vec![Stage {
                name: "build".into(),
                when: None,
                jobs: vec![Job {
                    name: "compile".into(),
                    exec_env: None,
                    labels: vec![],
                    when: None,
                    env: vec![],
                    allow_failure: false,
                    retry_count: 0,
                    timeout_minutes: 0,
                    artifact_uploads: vec![],
                    artifact_downloads: vec![],
                    caches: vec![],
                    secrets: vec![],
                    steps: vec![Step::Shell {
                        command: "echo ok".into(),
                        shell: Some(Shell::Bash),
                        when: None,
                    }],
                }],
            }],
            revision: None,
        }
    }

    async fn management_request(
        runtime: &Runtime,
        headers: &HeaderMap,
        method: axum::http::Method,
        path: &str,
        body: &str,
    ) -> Response {
        use tower::ServiceExt;
        let mut request = axum::http::Request::builder()
            .method(method)
            .uri(format!("/api/v1{path}"))
            .header(header::CONTENT_TYPE, "application/json")
            .extension(ConnectInfo(
                "127.0.0.1:12345".parse::<SocketAddr>().unwrap(),
            ))
            .body(axum::body::Body::from(body.to_owned()))
            .expect("management request");
        request.headers_mut().extend(headers.clone());
        crate::api::router(
            runtime.http_state(),
            runtime.config.data_dir.join(crate::config::WEB_DIR),
        )
        .oneshot(request)
        .await
        .expect("management response")
    }

    async fn response_json(response: Response) -> Value {
        serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 100_000)
                .await
                .expect("response body"),
        )
        .expect("json response")
    }

    async fn authorized_headers(runtime: &Runtime) -> HeaderMap {
        let token = runtime.setup_app.take_startup_token().expect("setup token");
        let mut headers = HeaderMap::new();
        headers.insert("sec-fetch-site", "same-origin".parse().expect("origin"));
        let response = management_request(
            runtime,
            &headers,
            axum::http::Method::POST,
            "/auth/setup/verify",
            &json!({ "token": token }).to_string(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        headers.insert(
            header::COOKIE,
            response.headers()[header::SET_COOKIE]
                .to_str()
                .expect("setup cookie")
                .split(';')
                .next()
                .expect("cookie pair")
                .parse()
                .expect("cookie header"),
        );
        headers
    }

    #[test]
    fn postgres_startup_master_key_policy_creates_and_validates_local_key() {
        let dir = crate::test_tempdir::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir");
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

        ensure_master_key(&config).expect("first startup creates key");
        assert!(config.master_key_path.is_file());

        std::fs::write(&config.master_key_path, [0u8; 16]).expect("corrupt key");
        assert!(
            ensure_master_key(&config).is_err(),
            "corrupt key must fail startup"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fresh_setup_does_not_open_sqlite_until_it_is_selected() {
        let dir = crate::test_tempdir::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir");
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
        let runtime = Runtime::new(config).await.expect("runtime");
        let db = dir.path().join(crate::config::DB_FILE_NAME);
        assert!(!db.exists());
        let headers = authorized_headers(&runtime).await;
        let prepared = management_request(
            &runtime,
            &headers,
            axum::http::Method::POST,
            "/auth/setup/database",
            r#"{"database_backend":"sqlite"}"#,
        )
        .await;
        assert_eq!(prepared.status(), StatusCode::OK);
        let response = management_request(
            &runtime,
            &headers,
            axum::http::Method::POST,
            "/auth/setup/complete",
            r#"{"username":"admin","password":"admin-password"}"#,
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        assert!(db.exists());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_postgres_probe_leaves_setup_retryable_and_no_sqlite_file() {
        let dir = crate::test_tempdir::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir");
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
        let runtime = Runtime::new(config).await.expect("runtime");
        let response = management_request(
            &runtime,
            &authorized_headers(&runtime).await,
            axum::http::Method::POST,
            "/auth/setup/database",
            r#"{"database_backend":"postgresql","postgres":{"host":"127.0.0.1","port":1,"database":"missing","username":"app","password":"secret"}}"#,
        ).await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(runtime.setup_needed().await.expect("setup status"));
        assert!(!dir.path().join(crate::config::DB_FILE_NAME).exists());
        let file = std::fs::read_to_string(dir.path().join(crate::config::CONFIG_FILE_NAME))
            .expect("config file");
        assert!(
            crate::config::parse_toml(&file)
                .expect("parse")
                .database
                .backend
                .is_none()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn partial_postgres_override_is_read_only_and_password_is_masked() {
        let dir = crate::test_tempdir::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir");
        let cli = crate::config::Overrides {
            database: crate::database_config::DatabaseOverrides {
                backend: Some("postgresql".into()),
                host: Some("db.example.test".into()),
                password: Some("cli-secret".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        let config = Config::load(
            crate::directories::Directories {
                config: dir.path().to_path_buf(),
                data: dir.path().to_path_buf(),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            cli,
            Default::default(),
        )
        .expect("config");
        let runtime = Runtime::new(config).await.expect("runtime");
        let headers = authorized_headers(&runtime).await;
        let view = management_request(
            &runtime,
            &headers,
            axum::http::Method::GET,
            "/auth/setup/config",
            "",
        )
        .await;
        assert_eq!(view.status(), StatusCode::OK);
        let view: Value = serde_json::from_slice(
            &axum::body::to_bytes(view.into_body(), 100_000)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(view["database"]["backend"]["value"], "postgresql");
        assert_eq!(view["database"]["backend"]["editable"], false);
        assert_eq!(view["database"]["postgres"]["host"]["editable"], false);
        assert_eq!(view["database"]["postgres"]["password"]["configured"], true);
        assert!(!view.to_string().contains("cli-secret"));
        let error = management_request(
            &runtime,
            &headers,
            axum::http::Method::POST,
            "/auth/setup/complete",
            r#"{"username":"admin","password":"admin-password","database_backend":"sqlite"}"#,
        )
        .await;
        assert_eq!(error.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    /// Exercises a failed real PostgreSQL Setup followed by correction in the
    /// same Setup session. CI provides a disposable database for this test.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires SISYPHUS_TEST_POSTGRES_* connection fields"]
    async fn postgres_setup_failures_can_retry_without_sqlite_fallback() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/.test-temp");
        std::fs::create_dir_all(&root).expect("test root");
        let dir = crate::test_tempdir::tempdir_in(root).expect("data dir");
        let read = |name: &str| {
            std::env::var(format!("SISYPHUS_TEST_POSTGRES_{name}"))
                .expect("PostgreSQL test setting")
        };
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
        .expect("unselected config");
        let runtime = Runtime::new(config).await.expect("setup runtime");
        let headers = authorized_headers(&runtime).await;
        let candidate = |username: &str, password: &str, tls: &str| {
            json!({
                "database_backend":"postgresql",
                "postgres": {
                    "host": read("HOST"),
                    "port": read("PORT").parse::<u16>().expect("port"),
                    "database": read("DATABASE"),
                    "username": username,
                    "password": password,
                    "tls": tls
                }
            })
            .to_string()
        };
        let error = management_request(
            &runtime,
            &headers,
            axum::http::Method::POST,
            "/auth/setup/database",
            &candidate(&read("USERNAME"), "wrong-password", "disable"),
        )
        .await;
        assert_eq!(error.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(runtime.setup_needed().await.expect("retryable"));
        assert!(!dir.path().join(crate::config::DB_FILE_NAME).exists());
        let file = std::fs::read_to_string(dir.path().join(crate::config::CONFIG_FILE_NAME))
            .expect("config");
        assert!(
            crate::config::parse_toml(&file)
                .expect("toml")
                .database
                .backend
                .is_none()
        );

        let error = management_request(
            &runtime,
            &headers,
            axum::http::Method::POST,
            "/auth/setup/database",
            &candidate("sisyphus_readonly", "test-readonly", "disable"),
        )
        .await;
        assert_eq!(error.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            runtime
                .setup_needed()
                .await
                .expect("retry after privilege failure")
        );

        let error = management_request(
            &runtime,
            &headers,
            axum::http::Method::POST,
            "/auth/setup/database",
            &candidate(&read("USERNAME"), &read("PASSWORD"), "verify-full"),
        )
        .await;
        assert_eq!(error.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            runtime
                .setup_needed()
                .await
                .expect("retry after TLS failure")
        );

        let options = sqlx::postgres::PgConnectOptions::new()
            .host(&read("HOST"))
            .port(read("PORT").parse().expect("port"))
            .database(&read("DATABASE"))
            .username(&read("USERNAME"))
            .password(&read("PASSWORD"))
            .ssl_mode(sqlx::postgres::PgSslMode::Disable);
        let pool = sqlx::PgPool::connect_with(options)
            .await
            .expect("migration fixture database");
        sqlx::query("CREATE TABLE instance_setup (broken INTEGER)")
            .execute(&pool)
            .await
            .expect("conflicting prior schema");
        let error = management_request(
            &runtime,
            &headers,
            axum::http::Method::POST,
            "/auth/setup/database",
            &candidate(&read("USERNAME"), &read("PASSWORD"), "disable"),
        )
        .await;
        assert_eq!(error.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            runtime
                .setup_needed()
                .await
                .expect("retry after migration failure")
        );
        assert!(!dir.path().join(INSTALLATION_ID_FILE).exists());
        assert!(!dir.path().join(crate::config::DB_FILE_NAME).exists());
        sqlx::query("DROP TABLE instance_setup")
            .execute(&pool)
            .await
            .expect("remove migration blocker");
        pool.close().await;

        let response = management_request(
            &runtime,
            &headers,
            axum::http::Method::POST,
            "/auth/setup/database",
            &candidate(&read("USERNAME"), &read("PASSWORD"), "disable"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let completed = management_request(
            &runtime,
            &headers,
            axum::http::Method::POST,
            "/auth/setup/complete",
            r#"{"username":"owner","password":"owner-password"}"#,
        )
        .await;
        assert_eq!(completed.status(), StatusCode::CREATED);
        assert!(!runtime.setup_needed().await.expect("initialized"));
        assert!(!dir.path().join(crate::config::DB_FILE_NAME).exists());
    }

    /// Requires an empty disposable PostgreSQL database owned by a non-superuser.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires SISYPHUS_TEST_POSTGRES_* connection fields"]
    async fn postgres_setup_login_restart_and_identity_contract() {
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/postgres-tests");
        std::fs::create_dir_all(&root).expect("test root");
        let dir = crate::test_tempdir::tempdir_in(root).expect("data dir");
        let read = |name: &str| {
            std::env::var(format!("SISYPHUS_TEST_POSTGRES_{name}"))
                .expect("test PostgreSQL configuration")
        };
        let env = crate::config::Overrides {
            database: crate::database_config::DatabaseOverrides {
                backend: Some("postgresql".into()),
                host: Some(read("HOST")),
                port: Some(read("PORT")),
                database: Some(read("DATABASE")),
                username: Some(read("USERNAME")),
                password: Some(read("PASSWORD")),
                tls: Some(read("TLS")),
                ..Default::default()
            },
            ..Default::default()
        };
        let config = Config::load(
            crate::directories::Directories {
                config: dir.path().to_path_buf(),
                data: dir.path().to_path_buf(),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            Default::default(),
            env.clone(),
        )
        .expect("config");
        let runtime = Runtime::new(config).await.expect("migrate");
        assert!(runtime.setup_needed().await.unwrap());
        let headers = authorized_headers(&runtime).await;
        let view = management_request(
            &runtime,
            &headers,
            axum::http::Method::GET,
            "/auth/setup/config",
            "",
        )
        .await;
        let view: Value = serde_json::from_slice(
            &axum::body::to_bytes(view.into_body(), 100_000)
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(
            view["database"]["postgres"]["password"]
                .get("value")
                .is_none()
        );
        let response = management_request(
            &runtime,
            &headers,
            axum::http::Method::POST,
            "/auth/setup/complete",
            r#"{"username":"owner","password":"owner-password","database_backend":"postgresql"}"#,
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        assert!(!runtime.setup_needed().await.unwrap());
        assert!(!dir.path().join(crate::config::DB_FILE_NAME).exists());
        let response = management_request(
            &runtime,
            &HeaderMap::new(),
            axum::http::Method::POST,
            "/auth/login",
            r#"{"username":"owner","password":"owner-password"}"#,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        let mut session_headers = headers.clone();
        session_headers.insert(header::COOKIE, cookie.parse().unwrap());
        let me = management_request(
            &runtime,
            &session_headers,
            axum::http::Method::GET,
            "/auth/me",
            "",
        )
        .await;
        assert_eq!(response_json(me).await["username"], "owner");
        assert_eq!(
            management_request(
                &runtime,
                &headers,
                axum::http::Method::GET,
                "/auth/setup/config",
                "",
            )
            .await
            .status(),
            StatusCode::NOT_FOUND
        );
        drop(runtime);
        let config = Config::load(
            crate::directories::Directories {
                config: dir.path().to_path_buf(),
                data: dir.path().to_path_buf(),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            Default::default(),
            env.clone(),
        )
        .expect("reload");
        let restarted = Runtime::new(config).await.expect("idempotent migration");
        for (method, path) in [
            (axum::http::Method::GET, "/auth/tokens"),
            (axum::http::Method::POST, "/auth/tokens"),
            (axum::http::Method::DELETE, "/auth/tokens/1"),
        ] {
            assert_eq!(
                management_request(&restarted, &HeaderMap::new(), method.clone(), path, "")
                    .await
                    .status(),
                StatusCode::UNAUTHORIZED,
                "未认证 PAT 请求应 401：{method} {path}"
            );
        }
        let route_me = management_request(
            &restarted,
            &session_headers,
            axum::http::Method::GET,
            "/auth/me",
            "",
        )
        .await;
        assert_eq!(
            route_me.status(),
            StatusCode::OK,
            "historical session through router"
        );
        let route_login = management_request(
            &restarted,
            &HeaderMap::new(),
            axum::http::Method::POST,
            "/auth/login",
            r#"{"username":"owner","password":"owner-password"}"#,
        )
        .await;
        assert_eq!(
            route_login.status(),
            StatusCode::OK,
            "historical credential through router"
        );
        let me = management_request(
            &restarted,
            &session_headers,
            axum::http::Method::GET,
            "/auth/me",
            "",
        )
        .await;
        assert_eq!(response_json(me).await["username"], "owner");
        let response = management_request(
            &restarted,
            &session_headers,
            axum::http::Method::POST,
            "/users",
            r#"{"username":"builder","password":"builder-password"}"#,
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let invalid_token = management_request(
            &restarted,
            &session_headers,
            axum::http::Method::POST,
            "/auth/tokens",
            r#"{"name":"   "}"#,
        )
        .await;
        assert_eq!(invalid_token.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let invalid_token: Value = serde_json::from_slice(
            &axum::body::to_bytes(invalid_token.into_body(), 100_000)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(invalid_token["code"], "VALIDATION_FAILED");
        assert!(
            invalid_token["detail"]["errors"]
                .as_array()
                .is_some_and(|errors| errors.iter().any(|error| error["path"] == "name"))
        );
        let token_response = management_request(
            &restarted,
            &session_headers,
            axum::http::Method::POST,
            "/auth/tokens",
            r#"{"name":"historical-cli"}"#,
        )
        .await;
        assert_eq!(token_response.status(), StatusCode::CREATED);
        let token_body: Value = serde_json::from_slice(
            &axum::body::to_bytes(token_response.into_body(), 100_000)
                .await
                .unwrap(),
        )
        .unwrap();
        let token = token_body["token"].as_str().unwrap();
        let token_id = token_body["id"].as_i64().expect("PAT id");
        let listed = management_request(
            &restarted,
            &session_headers,
            axum::http::Method::GET,
            "/auth/tokens",
            "",
        )
        .await;
        assert_eq!(listed.status(), StatusCode::OK);
        let listed: Value = serde_json::from_slice(
            &axum::body::to_bytes(listed.into_body(), 100_000)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(listed[0]["name"], "historical-cli");
        assert!(listed[0].get("token").is_none());
        let mut bearer = HeaderMap::new();
        bearer.insert(
            header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        let route_bearer =
            management_request(&restarted, &bearer, axum::http::Method::GET, "/auth/me", "").await;
        assert_eq!(route_bearer.status(), StatusCode::OK);
        let revoked = management_request(
            &restarted,
            &session_headers,
            axum::http::Method::DELETE,
            &format!("/auth/tokens/{token_id}"),
            "",
        )
        .await;
        assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            management_request(&restarted, &bearer, axum::http::Method::GET, "/auth/me", "")
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let revoked_audit = management_request(
            &restarted,
            &session_headers,
            axum::http::Method::GET,
            "/audit?event=pat_revoked",
            "",
        )
        .await;
        assert_eq!(revoked_audit.status(), StatusCode::OK);
        let revoked_entries: Value = serde_json::from_slice(
            &axum::body::to_bytes(revoked_audit.into_body(), 100_000)
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(
            revoked_entries
                .as_array()
                .is_some_and(|entries| entries.iter().any(|entry| entry["event"] == "pat_revoked"))
        );
        let audit = management_request(
            &restarted,
            &session_headers,
            axum::http::Method::GET,
            "/audit?event=pat_created",
            "",
        )
        .await;
        assert_eq!(audit.status(), StatusCode::OK);
        let entries: Value = serde_json::from_slice(
            &axum::body::to_bytes(audit.into_body(), 100_000)
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(
            entries
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["event"] == "pat_created")
        );
        let response = management_request(
            &restarted,
            &session_headers,
            axum::http::Method::POST,
            "/projects",
            r#"{"name":"sample","scm_type":"none","scm_url":""}"#,
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let response = management_request(
            &restarted,
            &session_headers,
            axum::http::Method::PUT,
            "/projects/sample/members",
            r#"[{"username":"builder","role":"viewer"}]"#,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let definition = serde_json::to_string(&sample_pipeline()).unwrap();
        let response = management_request(
            &restarted,
            &session_headers,
            axum::http::Method::PUT,
            "/projects/sample/pipelines/build",
            &definition,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let response = management_request(
            &restarted,
            &session_headers,
            axum::http::Method::PUT,
            "/user/pipeline-favorites/sample/build",
            "",
        )
        .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let response = management_request(
            &restarted,
            &session_headers,
            axum::http::Method::POST,
            "/projects/sample/pipelines/build/triggers",
            r#"{"kind":"cron","cron":{"expr":"0 * * * *"}}"#,
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let response = management_request(&restarted, &session_headers, axum::http::Method::PUT,
            "/config/smtp", r#"{"host":"mail.example","port":587,"tls":"starttls","from_address":"ci@example.com","password":"smtp-secret"}"#).await;
        assert_eq!(response.status(), StatusCode::OK);
        let response = management_request(
            &restarted,
            &session_headers,
            axum::http::Method::PUT,
            "/projects/sample/secrets/TOKEN",
            r#"{"value":"private-value"}"#,
        )
        .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let response = management_request(
            &restarted,
            &session_headers,
            axum::http::Method::GET,
            "/projects/sample/secrets",
            "",
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 100_000)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!([{"name":"TOKEN"}])
        );
        let viewer_login = management_request(
            &restarted,
            &HeaderMap::new(),
            axum::http::Method::POST,
            "/auth/login",
            r#"{"username":"builder","password":"builder-password"}"#,
        )
        .await;
        assert_eq!(viewer_login.status(), StatusCode::OK);
        let viewer_cookie = viewer_login.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        let mut viewer_headers = session_headers.clone();
        viewer_headers.insert(header::COOKIE, viewer_cookie.parse().unwrap());
        let viewer_token = management_request(
            &restarted,
            &viewer_headers,
            axum::http::Method::POST,
            "/auth/tokens",
            r#"{"name":"viewer-cli"}"#,
        )
        .await;
        assert_eq!(viewer_token.status(), StatusCode::CREATED);
        let viewer_token_body: Value = serde_json::from_slice(
            &axum::body::to_bytes(viewer_token.into_body(), 100_000)
                .await
                .unwrap(),
        )
        .unwrap();
        let mut viewer_bearer = HeaderMap::new();
        viewer_bearer.insert(
            header::AUTHORIZATION,
            format!("Bearer {}", viewer_token_body["token"].as_str().unwrap())
                .parse()
                .unwrap(),
        );
        assert_eq!(
            management_request(
                &restarted,
                &viewer_bearer,
                axum::http::Method::GET,
                "/auth/me",
                "",
            )
            .await
            .status(),
            StatusCode::OK
        );
        let response = management_request(
            &restarted,
            &viewer_headers,
            axum::http::Method::GET,
            "/projects/sample",
            "",
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let response = management_request(
            &restarted,
            &viewer_headers,
            axum::http::Method::GET,
            "/projects/sample/secrets",
            "",
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let disabled = management_request(
            &restarted,
            &session_headers,
            axum::http::Method::PATCH,
            "/users/builder",
            r#"{"disabled":true}"#,
        )
        .await;
        assert_eq!(disabled.status(), StatusCode::OK);
        assert_eq!(
            management_request(
                &restarted,
                &viewer_headers,
                axum::http::Method::GET,
                "/auth/me",
                "",
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            management_request(
                &restarted,
                &viewer_bearer,
                axum::http::Method::GET,
                "/auth/me",
                "",
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );
        // Fresh connection and migration run retain project, membership and secret metadata.
        let config = Config::load(
            crate::directories::Directories {
                config: dir.path().to_path_buf(),
                data: dir.path().to_path_buf(),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            Default::default(),
            env.clone(),
        )
        .unwrap();
        drop(restarted);
        let restarted = Runtime::new(config).await.expect("management restart");
        let response = management_request(
            &restarted,
            &session_headers,
            axum::http::Method::GET,
            "/projects",
            "",
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 100_000)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()[0]["name"],
            "sample"
        );
        let store = restarted.persistence.read().await.clone().unwrap();
        assert!(store.acquire_instance_lock().await.is_err());
        assert_eq!(
            management_request(
                &restarted,
                &session_headers,
                axum::http::Method::POST,
                "/auth/logout",
                "",
            )
            .await
            .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            management_request(
                &restarted,
                &session_headers,
                axum::http::Method::GET,
                "/auth/me",
                "",
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );
        drop(restarted);
        let lock = store.acquire_instance_lock().await.unwrap();
        assert!(store.acquire_instance_lock().await.is_err());
        drop(lock);
        drop(store);
        std::fs::write(dir.path().join(INSTALLATION_ID_FILE), "wrong-instance").unwrap();
        let config = Config::load(
            crate::directories::Directories {
                config: dir.path().to_path_buf(),
                data: dir.path().to_path_buf(),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            Default::default(),
            env,
        )
        .unwrap();
        assert!(matches!(
            Runtime::new(config).await,
            Err(PgError::Identity(_))
        ));
    }

    /// Run against an empty disposable database, serially with the setup test.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires SISYPHUS_TEST_POSTGRES_* connection fields"]
    async fn postgres_agent_api_scheduler_and_grpc_complete_build() {
        use sisyphus_proto::agent::{
            ChannelMessage, Handshake, JobPhase, JobStatus,
            agent_channel_client::AgentChannelClient, channel_message::Kind,
        };
        use sisyphus_store::execution::{builds::BuildStatus, jobs::JobStatus as StoredJobStatus};
        use std::time::Duration;
        use tower::ServiceExt;

        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/postgres-tests");
        std::fs::create_dir_all(&root).unwrap();
        let dir = crate::test_tempdir::tempdir_in(root).unwrap();
        let read = |name: &str| std::env::var(format!("SISYPHUS_TEST_POSTGRES_{name}")).unwrap();
        let env = crate::config::Overrides {
            database: crate::database_config::DatabaseOverrides {
                backend: Some("postgresql".into()),
                host: Some(read("HOST")),
                port: Some(read("PORT")),
                database: Some(read("DATABASE")),
                username: Some(read("USERNAME")),
                password: Some(read("PASSWORD")),
                tls: Some(read("TLS")),
                ..Default::default()
            },
            ..Default::default()
        };
        let config = Config::load(
            crate::directories::Directories {
                config: dir.path().to_path_buf(),
                data: dir.path().to_path_buf(),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            Default::default(),
            env,
        )
        .unwrap();
        let runtime = Runtime::new(config).await.expect("PostgreSQL migration");
        let setup_headers = authorized_headers(&runtime).await;
        assert_eq!(
            management_request(
                &runtime,
                &setup_headers,
                axum::http::Method::POST,
                "/auth/setup/complete",
                r#"{"username":"owner","password":"owner-password","database_backend":"postgresql"}"#,
            )
            .await
            .status(),
            StatusCode::CREATED
        );
        let login_response = management_request(
            &runtime,
            &HeaderMap::new(),
            axum::http::Method::POST,
            "/auth/login",
            r#"{"username":"owner","password":"owner-password"}"#,
        )
        .await;
        assert_eq!(login_response.status(), StatusCode::OK);
        let cookie = login_response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, cookie.parse().unwrap());
        headers.insert("sec-fetch-site", "same-origin".parse().unwrap());

        let api = |method, path: &str, body: &str| {
            let mut request = axum::http::Request::builder()
                .method(method)
                .uri(if path.starts_with("/api/v1/") {
                    path.to_owned()
                } else {
                    format!("/api/v1{path}")
                })
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(body.to_owned()))
                .unwrap();
            request.headers_mut().extend(headers.clone());
            request
        };
        assert_eq!(
            management_request(
                &runtime,
                &headers,
                axum::http::Method::POST,
                "/projects",
                r#"{"name":"sample","scm_type":"none","scm_url":""}"#
            )
            .await
            .status(),
            StatusCode::CREATED
        );
        let mut pipeline = sample_pipeline();
        pipeline.stages[0].jobs[0].retry_count = 1;
        pipeline.stages[0].jobs[0].artifact_uploads = vec![
            sisyphus_model::pipeline::ArtifactUpload {
                name: "result".into(),
                path: "result".into(),
            },
            sisyphus_model::pipeline::ArtifactUpload {
                name: "directory".into(),
                path: "directory".into(),
            },
        ];
        assert_eq!(
            management_request(
                &runtime,
                &headers,
                axum::http::Method::PUT,
                "/projects/sample/pipelines/build",
                &serde_json::to_string(&pipeline).unwrap()
            )
            .await
            .status(),
            StatusCode::OK
        );

        let created = crate::api::router(runtime.http_state(), PathBuf::new())
            .oneshot(api(
                axum::http::Method::POST,
                "/api/v1/agents",
                r#"{"name":"runner","max_concurrency":1}"#,
            ))
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::CREATED);
        let bytes = axum::body::to_bytes(created.into_body(), 100_000)
            .await
            .unwrap();
        let created: Value = serde_json::from_slice(&bytes).unwrap();
        let code = created["register_code"].as_str().unwrap();
        let registered = crate::api::router(runtime.http_state(), PathBuf::new())
            .oneshot(api(
                axum::http::Method::POST,
                "/api/v1/agent/register",
                &serde_json::json!({"name":"runner","register_code":code}).to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(registered.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(registered.into_body(), 100_000)
            .await
            .unwrap();
        let registered: Value = serde_json::from_slice(&bytes).unwrap();
        let token = registered["token"].as_str().unwrap();
        let replay = crate::api::router(runtime.http_state(), PathBuf::new())
            .oneshot(api(
                axum::http::Method::POST,
                "/api/v1/agent/register",
                &serde_json::json!({"name":"runner","register_code":code}).to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(replay.status(), StatusCode::CONFLICT);
        let agents = runtime.persistence.read().await.as_ref().unwrap().agents();
        assert!(
            agents
                .agent_by_token(&crate::auth::token_hash(token))
                .await
                .unwrap()
                .is_some()
        );

        let sessions = runtime.sessions.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let service = grpc::PgAgentChannel::service(runtime.clone(), sessions.clone());
        let server = tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(service)
                .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
                .await
                .unwrap();
        });
        let channel = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(channel) =
                    tonic::transport::Endpoint::from_shared(format!("http://{address}"))
                        .unwrap()
                        .connect()
                        .await
                {
                    break channel;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let mut client = AgentChannelClient::new(channel);
        let (sender, receiver) = tokio::sync::mpsc::channel(8);
        sender
            .send(ChannelMessage {
                kind: Some(Kind::Handshake(Handshake {
                    agent_version: Some(sisyphus_proto::version::VERSION),
                    agent_name: "runner".into(),
                })),
            })
            .await
            .unwrap();
        let mut request =
            tonic::Request::new(tokio_stream::wrappers::ReceiverStream::new(receiver));
        request
            .metadata_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        let mut inbound = client.connect(request).await.unwrap().into_inner();
        assert!(matches!(
            inbound.message().await.unwrap().unwrap().kind,
            Some(Kind::Handshake(_))
        ));

        let started = crate::api::router(runtime.http_state(), PathBuf::new())
            .oneshot(api(
                axum::http::Method::POST,
                "/api/v1/projects/sample/pipelines/build/builds",
                "{}",
            ))
            .await
            .unwrap();
        assert_eq!(started.status(), StatusCode::ACCEPTED);
        let store = runtime.persistence.read().await.as_ref().unwrap().clone();
        let execution = store.execution();
        let engine = engine::PgEngine::new(
            store.clone(),
            runtime.config.master_key_path.clone(),
            runtime.config.build_data_backend,
        );
        let agents = runtime.agent_app.clone();
        grpc::scheduler_pass(&execution, &agents, &engine, &sessions, 60_000)
            .await
            .unwrap();
        let dispatched = tokio::time::timeout(Duration::from_secs(5), inbound.message())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let Some(Kind::JobSpec(spec)) = dispatched.kind else {
            panic!("job spec expected")
        };
        let job_id = spec.job_id.parse::<i64>().unwrap();
        assert_eq!(
            execution.job(job_id).await.unwrap().unwrap().status,
            StoredJobStatus::Running
        );
        sender
            .send(ChannelMessage {
                kind: Some(Kind::JobStatus(JobStatus {
                    job_id: spec.job_id,
                    phase: JobPhase::JobSucceeded as i32,
                    exit_code: Some(0),
                    detail: String::new(),
                    execution_finished_at_ms: Some(now_ms()),
                })),
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let job = execution.job(job_id).await.unwrap().unwrap();
                if job.status == StoredJobStatus::Succeeded {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let project = store
            .business_management()
            .get_project_by_name("sample")
            .await
            .unwrap()
            .unwrap();
        // The channel commits the job status before the engine advances its build.
        // Observing a succeeded job is not a barrier for build completion.
        let build = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let build = execution
                    .build_by_number(project.id, "build", 1)
                    .await
                    .unwrap()
                    .unwrap();
                if build.status.is_terminal() {
                    break build;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the engine must advance the build after the terminal job report");
        assert_eq!(build.status, BuildStatus::Succeeded);

        // #174: drive the PostgreSQL object routes through the real router.
        let agent_request = |method, path: &str, body: &str| {
            axum::http::Request::builder()
                .method(method)
                .uri(format!("/api/v1{path}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(body.to_owned()))
                .unwrap()
        };
        let objects = crate::api::router(runtime.http_state(), PathBuf::new());
        let upload = objects
            .clone()
            .oneshot(agent_request(
                axum::http::Method::POST,
                &format!("/agent/artifacts/{job_id}/result"),
                "postgres artifact",
            ))
            .await
            .unwrap();
        assert_eq!(upload.status(), StatusCode::CREATED);
        let concurrent = (0..8).map(|_| {
            let objects = objects.clone();
            let request = agent_request(
                axum::http::Method::POST,
                &format!("/agent/artifacts/{job_id}/result"),
                "postgres artifact",
            );
            async move { objects.oneshot(request).await.unwrap().status() }
        });
        let statuses = tokio::time::timeout(
            Duration::from_secs(10),
            futures::future::join_all(concurrent),
        )
        .await
        .expect("concurrent publication must not exhaust the pool");
        assert!(statuses.iter().all(|status| *status == StatusCode::CREATED));
        let download = objects
            .clone()
            .oneshot(api(
                axum::http::Method::GET,
                "/projects/sample/pipelines/build/builds/1/artifacts/result",
                "",
            ))
            .await
            .unwrap();
        assert_eq!(download.status(), StatusCode::OK);
        assert_eq!(
            axum::body::to_bytes(download.into_body(), 100_000)
                .await
                .unwrap()
                .as_ref(),
            b"postgres artifact"
        );
        let denied = objects
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/api/v1/projects/sample/pipelines/build/builds/1/artifacts/result")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);

        let created_set = objects.clone().oneshot(agent_request(axum::http::Method::POST,
            &format!("/agent/artifacts/{job_id}/sets"),
            r#"{"name":"directory","entries":[{"path":"empty","kind":"directory","size":0,"sha256":"","executable":false}]}"#)).await.unwrap();
        assert_eq!(created_set.status(), StatusCode::OK);
        let created_set: Value = serde_json::from_slice(
            &axum::body::to_bytes(created_set.into_body(), 100_000)
                .await
                .unwrap(),
        )
        .unwrap();
        let set_id = created_set["set"]["id"].as_i64().unwrap();
        let published = objects
            .clone()
            .oneshot(agent_request(
                axum::http::Method::POST,
                &format!("/agent/artifacts/{job_id}/sets/{set_id}/publish"),
                "",
            ))
            .await
            .unwrap();
        assert_eq!(published.status(), StatusCode::CREATED);
        assert_eq!(
            store
                .artifacts(30)
                .set(set_id)
                .await
                .unwrap()
                .unwrap()
                .state,
            sisyphus_store::artifacts::postgres::ArtifactSetState::Ready
        );

        use sisyphus_store::logs::{LogStore, LogStream, LogStreamEvent};
        let loc = sisyphus_store::logs::location(build.id, job_id, 1);
        let events = vec![LogStreamEvent::Output {
            seq: 0,
            stream: LogStream::Stdout,
            text: "postgres log\n".into(),
        }];
        let chunk = sisyphus_store::logs::encode_chunk(&events);
        store
            .log_chunks()
            .append(loc, vec![chunk.clone(), chunk])
            .await
            .unwrap();
        assert_eq!(
            store.log_chunks().read_from(loc, 0).await.unwrap().len(),
            1,
            "replay is idempotent"
        );
        let logs = objects
            .clone()
            .oneshot(api(
                axum::http::Method::GET,
                &format!(
                    "/projects/sample/pipelines/build/builds/1/jobs/{}/attempts/1/logs",
                    pipeline.stages[0].jobs[0].name
                ),
                "",
            ))
            .await
            .unwrap();
        assert_eq!(logs.status(), StatusCode::OK);
        assert_eq!(
            axum::body::to_bytes(logs.into_body(), 100_000)
                .await
                .unwrap()
                .as_ref(),
            b"postgres log\n"
        );

        use sha2::Digest;
        let sha256 = format!("{:x}", sha2::Sha256::digest(b"SYLOGA01"));
        let index = sisyphus_store::logs::postgres::log_archives::ArchiveIndex {
            execution_finished_at_ms: Some(now_ms()),
            job_id: job_id.to_string(),
            attempt: 1,
            first_seq: None,
            last_seq: None,
            raw_bytes: 0,
            compressed_bytes: 8,
            sha256: sha256.clone(),
            frames: vec![],
        };
        let mut archive_request = agent_request(
            axum::http::Method::POST,
            &format!("/agent/log-archives/{job_id}/1?size=8&sha256={sha256}"),
            "SYLOGA01",
        );
        archive_request.headers_mut().insert(
            "x-sisyphus-archive-index",
            serde_json::to_string(&index).unwrap().parse().unwrap(),
        );
        assert_eq!(
            objects
                .clone()
                .oneshot(archive_request)
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        let archives = store.log_archives(&runtime.config.data_dir);
        assert_eq!(archives.load_index(job_id, 1).await.unwrap(), Some(index));
        assert_eq!(
            archives.status(job_id, 1).await.unwrap().unwrap().state,
            "ready"
        );

        let report = store
            .check_consistency(&runtime.config.data_dir.join("artifacts"), None, true)
            .await
            .unwrap();
        assert!(report.findings.is_empty(), "{:?}", report.findings);
        let deletions = store.deletions();
        let queued_deletion = deletions
            .enqueue_set(project.id, build.id, set_id, "owner")
            .await
            .unwrap();
        let retry = deletions
            .enqueue_set(project.id, build.id, set_id, "owner")
            .await
            .unwrap();
        assert_eq!(queued_deletion.id, retry.id, "deletion target uniqueness");
        assert!(maintenance::run_deletion_once(&runtime).await.unwrap());
        assert!(store.artifacts(30).set(set_id).await.unwrap().is_none());
        let cleanup = store
            .delete_build_data(&runtime.config.data_dir.join("artifacts"), build.id, None)
            .await
            .unwrap();
        assert_eq!(cleanup.artifact_meta_deleted, 1);
        assert_eq!(cleanup.logs_deleted, 1);
        assert_eq!(
            store
                .log_archives(&runtime.config.data_dir)
                .status(job_id, 1)
                .await
                .unwrap()
                .unwrap()
                .state,
            "lost"
        );
        assert!(
            store
                .artifacts(30)
                .list_with_created_at(build.id)
                .await
                .unwrap()
                .is_empty()
        );

        let meta = sisyphus_store::agents::UpgradePackageMeta {
            package_name: "sisyphus-agent-test-linux-x86_64".into(),
            version: store.agents().server_version(),
            target_os: sisyphus_store::agents::upgrade_packages::TargetOs::Linux,
            target_arch: sisyphus_store::agents::upgrade_packages::TargetArch::X86_64,
            size: 12,
            sha256: "a".repeat(64),
            created_at: now_ms(),
        };
        let agents = store.agents();
        agents.record_upgrade_package(&meta).await.unwrap();
        assert_eq!(
            agents.upgrade_package(&meta.package_name).await.unwrap(),
            Some(meta.clone())
        );
        assert!(
            agents
                .delete_upgrade_package(&meta.package_name)
                .await
                .unwrap()
        );

        let detail = crate::engine::TriggerDetail {
            by: "owner".into(),
            branch: None,
            commit: None,
            revision: None,
            params: vec![],
        };
        let (second, third) = tokio::join!(
            engine.start(
                "sample",
                "build",
                sisyphus_store::execution::builds::TriggerSource::Manual,
                detail.clone()
            ),
            engine.start(
                "sample",
                "build",
                sisyphus_store::execution::builds::TriggerSource::Manual,
                detail
            ),
        );
        let (second, third) = (second.unwrap(), third.unwrap());
        assert_ne!(second.number, third.number);
        let queued = if second.number < third.number {
            second
        } else {
            third
        };
        let (left, right) = tokio::join!(engine.drive(queued.id), engine.drive(queued.id));
        left.unwrap();
        right.unwrap();
        let jobs = execution.jobs_by_build(queued.id).await.unwrap();
        assert_eq!(
            jobs.len(),
            1,
            "concurrent drive inserts one job per attempt"
        );
        execution
            .transition_job(
                jobs[0].id,
                StoredJobStatus::Failed,
                Some(1),
                Some("test failure"),
                now_ms(),
                None,
            )
            .await
            .unwrap();
        let (left, right) = tokio::join!(
            execution.next_job_attempt(jobs[0].id),
            execution.next_job_attempt(jobs[0].id)
        );
        assert_eq!(left.unwrap().unwrap().id, right.unwrap().unwrap().id);
        assert_eq!(execution.jobs_by_build(queued.id).await.unwrap().len(), 2);

        let management = store.business_management();
        let cron = management
            .create_trigger(sisyphus_store::projects::triggers::TriggerInput {
                project_id: project.id,
                pipeline_name: "build".into(),
                kind: sisyphus_store::projects::triggers::TriggerKind::Cron,
                spec: crate::trigger::CronSpec {
                    expr: "* * * * *".into(),
                }
                .to_json(),
                enabled: true,
            })
            .await
            .unwrap();
        let probe = std::sync::Arc::new(crate::scm::FakeProbe::new());
        let triggers = trigger::PgTriggerEngine::new(
            store.clone(),
            runtime.config.master_key_path.clone(),
            runtime.config.build_data_backend,
            probe.clone(),
            store.triggers(),
        );
        let clock = now_ms();
        triggers.tick(clock + 60_000).await.unwrap();
        assert!(
            management
                .get_trigger(cron.id)
                .await
                .unwrap()
                .unwrap()
                .last_probe_at
                .is_some()
        );
        assert!(
            execution
                .list_builds(project.id, Some("build"), None, 100, 0)
                .await
                .unwrap()
                .iter()
                .any(|row| row.trigger == sisyphus_store::execution::builds::TriggerSource::Cron)
        );

        assert_eq!(management_request(&runtime, &headers, axum::http::Method::POST,
            "/projects", r#"{"name":"polled","scm_type":"git","scm_url":"https://example.com/repo","default_branch":"main"}"#).await.status(), StatusCode::CREATED);
        assert_eq!(
            management_request(
                &runtime,
                &headers,
                axum::http::Method::PUT,
                "/projects/polled/pipelines/build",
                &serde_json::to_string(&pipeline).unwrap()
            )
            .await
            .status(),
            StatusCode::OK
        );
        let polled = management
            .get_project_by_name("polled")
            .await
            .unwrap()
            .unwrap();
        let poll = management
            .create_trigger(sisyphus_store::projects::triggers::TriggerInput {
                project_id: polled.id,
                pipeline_name: "build".into(),
                kind: sisyphus_store::projects::triggers::TriggerKind::Poll,
                spec: crate::trigger::PollSpec {
                    interval_minutes: 1,
                }
                .to_json(),
                enabled: true,
            })
            .await
            .unwrap();
        probe.push_head(Some("first"));
        probe.push_head(Some("second"));
        triggers.tick(clock + 61_000).await.unwrap();
        assert_eq!(
            management
                .get_trigger(poll.id)
                .await
                .unwrap()
                .unwrap()
                .baseline_commit
                .as_deref(),
            Some("first")
        );
        triggers.tick(clock + 122_000).await.unwrap();
        assert_eq!(
            management
                .get_trigger(poll.id)
                .await
                .unwrap()
                .unwrap()
                .baseline_commit
                .as_deref(),
            Some("second")
        );
        assert!(
            execution
                .list_builds(polled.id, Some("build"), None, 100, 0)
                .await
                .unwrap()
                .iter()
                .any(|row| row.trigger == sisyphus_store::execution::builds::TriggerSource::Poll)
        );
        assert_eq!(probe.pending(), 0);
        // Preserve PostgreSQL's write barrier during an asynchronous build
        // deletion, including multipart grants/completion and set publication.
        let mut barrier_pipeline = pipeline.clone();
        barrier_pipeline.name = "write-barrier".into();
        assert_eq!(
            management_request(
                &runtime,
                &headers,
                axum::http::Method::PUT,
                "/projects/sample/pipelines/write-barrier",
                &serde_json::to_string(&barrier_pipeline).unwrap()
            )
            .await
            .status(),
            StatusCode::OK
        );
        let s3_build = execution
            .start_build(sisyphus_store::execution::StartBuild {
                project_id: project.id,
                pipeline_name: "write-barrier".into(),
                trigger: sisyphus_store::execution::builds::TriggerSource::Manual,
                trigger_detail: serde_json::to_string(&crate::engine::TriggerDetail {
                    by: "owner".into(),
                    branch: None,
                    commit: None,
                    revision: None,
                    params: vec![],
                })
                .unwrap(),
                data_backend: crate::config::BuildDataBackend::S3,
                snapshot: sisyphus_model::validate::BuildSnapshot::new(
                    barrier_pipeline,
                    sisyphus_model::pipeline::Revision {
                        number: 1,
                        operator: "owner".into(),
                        at_ms: now_ms(),
                    },
                ),
            })
            .await
            .unwrap();
        engine.drive(s3_build.id).await.unwrap();
        let s3_job = execution
            .jobs_by_build(s3_build.id)
            .await
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        let agent_id = execution
            .job(job_id)
            .await
            .unwrap()
            .unwrap()
            .agent_id
            .unwrap();
        assert!(
            store
                .agents()
                .dispatch_job(s3_job.id, agent_id, now_ms())
                .await
                .unwrap()
        );
        execution
            .transition_job(
                s3_job.id,
                StoredJobStatus::Succeeded,
                Some(0),
                None,
                now_ms(),
                None,
            )
            .await
            .unwrap();
        engine.drive(s3_build.id).await.unwrap();
        store
            .deletions()
            .enqueue_build(project.id, s3_build.id, "owner")
            .await
            .unwrap();
        let mut s3_runtime = runtime.clone();
        s3_runtime.s3 = Some(Arc::new(
            S3Client::new(&sisyphus_store::object_store::S3Config {
                endpoint: "https://s3.contract.invalid".into(),
                region: "contract".into(),
                bucket: "contract".into(),
                prefix: "contract".into(),
                access_key_id: "contract".into(),
                secret_access_key: "contract".into(),
                path_style: true,
                ca_path: None,
            })
            .unwrap(),
        ));
        let blocked_router = crate::api::router(s3_runtime.http_state(), PathBuf::new());
        for (suffix, body) in [
            ("sets", r#"{"name":"directory","entries":[]}"#),
            ("sets/1/publish", ""),
            ("result/upload-url", r#"{"size":1}"#),
            (
                "result/complete",
                r#"{"size":1,"sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#,
            ),
        ] {
            let response = tokio::time::timeout(
                Duration::from_secs(3),
                blocked_router.clone().oneshot(agent_request(
                    axum::http::Method::POST,
                    &format!("/agent/artifacts/{}/{suffix}", s3_job.id),
                    body,
                )),
            )
            .await
            .expect("write barrier must not deadlock")
            .unwrap();
            assert_eq!(response.status(), StatusCode::CONFLICT, "{suffix}");
            let body: Value = serde_json::from_slice(
                &axum::body::to_bytes(response.into_body(), 100_000)
                    .await
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(body["message"], "构建数据正在删除", "{suffix}");
        }
        server.abort();
    }
}
