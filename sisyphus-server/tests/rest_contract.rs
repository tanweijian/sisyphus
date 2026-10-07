//! Shared SQLite/PostgreSQL REST contract baseline.
//!
//! The scenarios below deliberately use only the composed Router and real
//! HTTP requests.  The PostgreSQL case is ignored unless a disposable test
//! database is supplied through `SISYPHUS_TEST_POSTGRES_*`, matching the other
//! PostgreSQL integration tests in this crate.

use std::{
    convert::Infallible,
    fs,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::ConnectInfo,
    http::{Request, StatusCode, header},
    response::Response,
};
use common::test_tempdir::TempDir;
use http_body_util::BodyExt;
use sisyphus_server::{
    config::{Config, Overrides},
    database_config::DatabaseConfig,
    postgres,
};
use sisyphus_store::object_store::{S3Client, S3Config};
use tower::ServiceExt;

#[path = "rest_contract/artifact_transfer_settings.rs"]
mod artifact_transfer_settings;
#[path = "rest_contract/build_storage.rs"]
mod build_storage;
mod common;
#[path = "rest_contract/execution.rs"]
mod execution;
#[path = "rest_contract/instance_settings.rs"]
mod instance_settings;
#[path = "rest_contract/platform.rs"]
mod platform;
#[path = "rest_contract/setup.rs"]
mod setup;
#[path = "rest_contract/setup_persistence.rs"]
mod setup_persistence;
#[path = "rest_contract/smtp.rs"]
mod smtp;
#[path = "rest_contract/transfer.rs"]
mod transfer;

const PEER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 52_000);

// Both adapters run in one process and therefore share the Prometheus recorder.
// Serialize the suites so one backend cannot change the other's metric sample.
static CONTRACT_METRICS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn bare_git_repository() -> (TempDir, PathBuf, String) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/.test-temp");
    fs::create_dir_all(&root).expect("test root");
    let dir = common::test_tempdir::tempdir_in(root).expect("SCM fixture directory");
    let source = dir.path().join("source");
    fs::create_dir_all(&source).expect("SCM source directory");
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(&source)
            .output()
            .expect("git command");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
    };
    git(&["init", "--quiet"]);
    git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(&["config", "user.email", "contract@sisyphus.local"]);
    git(&["config", "user.name", "Contract Test"]);
    git(&["config", "commit.gpgsign", "false"]);
    fs::write(source.join("README.md"), "contract\n").expect("SCM fixture file");
    git(&["add", "README.md"]);
    git(&["commit", "--quiet", "-m", "contract"]);
    let head = String::from_utf8(git(&["rev-parse", "HEAD"]).stdout)
        .expect("git head utf8")
        .trim()
        .to_owned();
    git(&["branch", "dev"]);
    let bare = dir.path().join("bare.git");
    let output = Command::new("git")
        .args(["clone", "--bare", "--quiet"])
        .arg(&source)
        .arg(&bare)
        .output()
        .expect("git clone --bare");
    assert!(
        output.status.success(),
        "git clone --bare: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    (dir, bare, head)
}

#[derive(Clone, Copy, Debug)]
enum Backend {
    Sqlite,
    Postgres,
}

struct ContractApp {
    backend: Backend,
    router: Router,
    setup_token: Option<String>,
    // Keep the SQLite TestApp alive so its temporary data directory remains
    // available for the whole contract run.
    _sqlite: Option<common::TestApp>,
    // PostgreSQL uses a data directory for the local installation identity and
    // setup files; keep its TempDir alive for the same reason.
    _postgres_dir: Option<TempDir>,
}

impl ContractApp {
    // Force a real persistence failure after the settings update, at the
    // audit write. The observable contract must prove the update rolled back.
    async fn reject_settings_audit(&self, reject: bool) {
        match self.backend {
            Backend::Sqlite => {
                self.seed_execution_history(if reject {
                    "CREATE TRIGGER reject_settings_audit BEFORE INSERT ON audit_log WHEN NEW.event_type IN ('instance_settings_changed', 'smtp_config_changed') BEGIN SELECT RAISE(ABORT, 'audit fixture failure'); END"
                } else { "DROP TRIGGER reject_settings_audit" }).await;
            }
            Backend::Postgres => {
                if reject {
                    self.seed_execution_history("CREATE FUNCTION reject_settings_audit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.event_type IN ('instance_settings_changed', 'smtp_config_changed') THEN RAISE EXCEPTION 'audit fixture failure'; END IF; RETURN NEW; END $$").await;
                    self.seed_execution_history("CREATE TRIGGER reject_settings_audit BEFORE INSERT ON audit_log FOR EACH ROW EXECUTE FUNCTION reject_settings_audit()").await;
                } else {
                    self.seed_execution_history("DROP TRIGGER reject_settings_audit ON audit_log")
                        .await;
                    self.seed_execution_history("DROP FUNCTION reject_settings_audit()")
                        .await;
                }
            }
        }
    }
    // Reassemble the production composition root over the same persisted data.
    // Keep directory guards alive, but give the new Router a fresh snapshot.
    async fn restarted_router(&mut self) -> Router {
        // A restart releases the old process's database lock before reopening.
        self.router = Router::new();
        match self.backend {
            Backend::Sqlite if self._sqlite.is_some() => {
                common::test_app_at(&self._sqlite.as_ref().unwrap().state.data_dir)
                    .await
                    .router
            }
            _ => {
                let dir = self._postgres_dir.as_ref().unwrap().path();
                let config = Config::load(
                    sisyphus_server::directories::Directories {
                        config: dir.to_path_buf(),
                        data: dir.to_path_buf(),
                        config_source: sisyphus_server::config::ConfigSource::Default,
                        data_source: sisyphus_server::config::ConfigSource::Default,
                    },
                    Overrides::default(),
                    Overrides::default(),
                )
                .unwrap();
                postgres::test_router(config).await.unwrap().0
            }
        }
    }
    /// Arrange historical scheduler data that has no HTTP write API. Assertions
    /// still observe only the composed Router, never private storage state.
    async fn seed_execution_history(&self, sql: &'static str) {
        match self.backend {
            Backend::Sqlite => {
                sqlx::query(sql)
                    .execute(&self._sqlite.as_ref().expect("SQLite fixture").pool)
                    .await
                    .expect("seed execution history");
            }
            Backend::Postgres => {
                use sqlx::postgres::{PgConnectOptions, PgSslMode};
                let connection = postgres_connection().expect("PostgreSQL fixture configuration");
                let options = PgConnectOptions::new()
                    .host(&connection.host)
                    .port(connection.port)
                    .database(&connection.database)
                    .username(&connection.username)
                    .password(&connection.password)
                    .ssl_mode(
                        connection
                            .tls
                            .parse::<PgSslMode>()
                            .expect("fixture TLS mode"),
                    );
                let pool = sqlx::PgPool::connect_with(options)
                    .await
                    .expect("fixture pool");
                sqlx::query(sql)
                    .execute(&pool)
                    .await
                    .expect("seed execution history");
                pool.close().await;
            }
        }
    }

    async fn unselected() -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/.test-temp");
        fs::create_dir_all(&root).expect("test root");
        let dir = common::test_tempdir::tempdir_in(root).expect("unselected data directory");
        let config = Config::load(
            sisyphus_server::directories::Directories {
                config: dir.path().to_path_buf(),
                data: dir.path().to_path_buf(),
                config_source: sisyphus_server::config::ConfigSource::Default,
                data_source: sisyphus_server::config::ConfigSource::Default,
            },
            Overrides::default(),
            Overrides::default(),
        )
        .expect("unselected test config");
        assert!(matches!(config.database, DatabaseConfig::Unselected));
        let (router, setup_token) = postgres::test_router(config)
            .await
            .expect("unselected router");
        Self {
            backend: Backend::Sqlite,
            router,
            setup_token,
            _sqlite: None,
            _postgres_dir: Some(dir),
        }
    }

    async fn sqlite() -> Self {
        let mut app = common::test_app().await;
        app.state = app
            .state
            .clone()
            .with_s3(Some(contract_s3_client()))
            .with_log_archive_backend(sisyphus_server::config::LogArchiveBackend::Local);
        let config = Config::load(
            sisyphus_server::directories::Directories {
                config: app.state.data_dir.clone(),
                data: app.state.data_dir.clone(),
                config_source: sisyphus_server::config::ConfigSource::Default,
                data_source: sisyphus_server::config::ConfigSource::Default,
            },
            Overrides {
                database: sisyphus_server::database_config::DatabaseOverrides {
                    backend: Some("sqlite".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
            Overrides::default(),
        )
        .unwrap();
        let (router, setup_token) =
            postgres::test_router_with_s3(config, Some(contract_s3_client()))
                .await
                .unwrap();
        app.router = router;
        app.setup_token = setup_token;
        Self {
            backend: Backend::Sqlite,
            router: app.router.clone(),
            setup_token: app.setup_token.clone(),
            _sqlite: Some(app),
            _postgres_dir: None,
        }
    }

    async fn postgres() -> Option<Self> {
        let connection = postgres_connection()?;
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/.test-temp");
        fs::create_dir_all(&root).expect("test root");
        let dir = common::test_tempdir::tempdir_in(root).expect("postgres data directory");
        write_postgres_config(dir.path(), &connection);
        let config = Config::load(
            sisyphus_server::directories::Directories {
                config: dir.path().to_path_buf(),
                data: dir.path().to_path_buf(),
                config_source: sisyphus_server::config::ConfigSource::Default,
                data_source: sisyphus_server::config::ConfigSource::Default,
            },
            Overrides::default(),
            Overrides::default(),
        )
        .expect("postgres test config");
        assert!(matches!(config.database, DatabaseConfig::Postgres(_)));
        let (router, setup_token) =
            postgres::test_router_with_s3(config, Some(contract_s3_client()))
                .await
                .expect("postgres router");
        Some(Self {
            backend: Backend::Postgres,
            router,
            setup_token,
            _sqlite: None,
            _postgres_dir: Some(dir),
        })
    }
}

fn contract_s3_client() -> S3Client {
    S3Client::new(&S3Config {
        endpoint: "https://s3.contract.invalid".into(),
        region: "contract-region".into(),
        bucket: "contract-bucket".into(),
        prefix: "contract-prefix".into(),
        access_key_id: "contract-access-key-sentinel".into(),
        secret_access_key: "contract-secret-key-sentinel".into(),
        path_style: true,
        ca_path: None,
    })
    .expect("contract S3 client")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unselected_setup_rejects_a_wrong_token_with_the_shared_error_contract() {
    let app = ContractApp::unselected().await;
    let response = request(
        &app,
        "POST",
        "/api/v1/auth/setup/verify",
        Some(r#"{"token":"wrong"}"#),
        None,
    )
    .await;

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let error = json(response).await;
    assert_eq!(error["code"], "SETUP_TOKEN_INVALID");
    assert_eq!(
        error["message"],
        "Setup Token 无效或已过期，请使用本次启动输出中的 Token"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unselected_setup_config_uses_the_shared_typed_contract() {
    let app = ContractApp::unselected().await;
    let token = app.setup_token.as_ref().expect("setup token");
    let verified = request(
        &app,
        "POST",
        "/api/v1/auth/setup/verify",
        Some(&serde_json::json!({ "token": token }).to_string()),
        None,
    )
    .await;
    assert_eq!(verified.status(), StatusCode::NO_CONTENT);
    let setup_cookie = response_cookie(&verified);
    for method in ["GET", "PUT"] {
        assert_eq!(
            request(
                &app,
                method,
                "/api/v1/config/smtp",
                Some("{}"),
                Some(&setup_cookie)
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );
    }

    let response = request(
        &app,
        "GET",
        "/api/v1/auth/setup/config",
        None,
        Some(&setup_cookie),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let config = json(response).await;
    assert_eq!(config["database"]["backend"]["value"], "unselected");
    assert_eq!(config["database"]["backend"]["source"], "default");
    assert_eq!(config["database"]["backend"]["editable"], true);
    assert!(
        config["database"]["backend"]
            .get("restart_required")
            .is_none()
    );
    assert!(config.get("database_backend").is_none());
    assert!(config.get("postgres").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unselected_sqlite_setup_completes_once_and_cannot_reopen() {
    let app = ContractApp::unselected().await;
    let token = app.setup_token.as_ref().expect("setup token");
    let verified = request(
        &app,
        "POST",
        "/api/v1/auth/setup/verify",
        Some(&serde_json::json!({ "token": token }).to_string()),
        None,
    )
    .await;
    let setup_cookie = response_cookie(&verified);
    let body = r#"{"username":"admin","password":"admin-password-1"}"#;
    let before_ready = request(
        &app,
        "POST",
        "/api/v1/auth/setup/complete",
        Some(body),
        Some(&setup_cookie),
    )
    .await;
    assert_eq!(before_ready.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let prepared = request(
        &app,
        "POST",
        "/api/v1/auth/setup/database",
        Some(r#"{"database_backend":"sqlite"}"#),
        Some(&setup_cookie),
    )
    .await;
    assert_eq!(prepared.status(), StatusCode::OK);
    assert_eq!(json(prepared).await["state"], "database_ready");

    let completed = request(
        &app,
        "POST",
        "/api/v1/auth/setup/complete",
        Some(body),
        Some(&setup_cookie),
    )
    .await;
    assert_eq!(completed.status(), StatusCode::CREATED);

    let status = request(&app, "GET", "/api/v1/auth/setup-status", None, None).await;
    assert_eq!(
        json(status).await,
        serde_json::json!({ "setup_needed": false })
    );

    let reopened = request(
        &app,
        "POST",
        "/api/v1/auth/setup/complete",
        Some(body),
        Some(&setup_cookie),
    )
    .await;
    assert_eq!(reopened.status(), StatusCode::NOT_FOUND);
    assert_eq!(json(reopened).await["code"], "NOT_FOUND");
}

struct PostgresConnection {
    host: String,
    port: u16,
    database: String,
    username: String,
    password: String,
    tls: String,
}

fn postgres_connection() -> Option<PostgresConnection> {
    let read = |name: &str| std::env::var(format!("SISYPHUS_TEST_POSTGRES_{name}")).ok();
    Some(PostgresConnection {
        host: read("HOST")?,
        port: read("PORT")?.parse().ok()?,
        database: read("DATABASE")?,
        username: read("USERNAME")?,
        password: read("PASSWORD")?,
        tls: read("TLS").unwrap_or_else(|| "disable".into()),
    })
}

fn write_postgres_config(data_dir: &Path, connection: &PostgresConnection) {
    let escape = |value: &str| value.replace('\\', "\\\\").replace('"', "\\\"");
    let text = format!(
        "[database]\nbackend = \"postgresql\"\n\n[database.postgres]\nhost = \"{}\"\nport = {}\ndatabase = \"{}\"\nusername = \"{}\"\npassword = \"{}\"\ntls = \"{}\"\n",
        escape(&connection.host),
        connection.port,
        escape(&connection.database),
        escape(&connection.username),
        escape(&connection.password),
        escape(&connection.tls),
    );
    fs::write(data_dir.join("config.toml"), text).expect("postgres config");
}

async fn request(
    app: &ContractApp,
    method: &str,
    path: &str,
    body: Option<&str>,
    cookie: Option<&str>,
) -> Response {
    request_with_same_origin(app, method, path, body, cookie, true).await
}

async fn request_with_same_origin(
    app: &ContractApp,
    method: &str,
    path: &str,
    body: Option<&str>,
    cookie: Option<&str>,
    same_origin: bool,
) -> Response {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .extension(ConnectInfo(PEER));
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    // The suite models the browser's same-origin request context.  Setup
    // verification is a public write endpoint and therefore needs this header
    // even before a cookie exists.
    if same_origin {
        builder = builder.header("sec-fetch-site", "same-origin");
    }
    if let Some(cookie) = cookie {
        builder = builder.header(header::COOKIE, cookie);
    }
    app.router
        .clone()
        .oneshot(
            builder
                .body(Body::from(body.unwrap_or_default().to_owned()))
                .expect("request"),
        )
        .await
        .expect("oneshot")
}

async fn concurrent_disable_request(
    app: &ContractApp,
    path: &str,
    cookie: &str,
    body_barrier: Arc<tokio::sync::Barrier>,
) -> Response {
    let body = Body::from_stream(futures::stream::once(async move {
        body_barrier.wait().await;
        Ok::<Bytes, Infallible>(Bytes::from_static(br#"{"disabled":true}"#))
    }));
    let request = Request::builder()
        .method("PATCH")
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, cookie)
        .header("sec-fetch-site", "same-origin")
        .extension(ConnectInfo(PEER))
        .body(body)
        .expect("concurrent disable request");
    app.router
        .clone()
        .oneshot(request)
        .await
        .expect("concurrent disable response")
}

async fn json(resp: Response) -> serde_json::Value {
    let status = resp.status();
    let body = resp
        .into_body()
        .collect()
        .await
        .expect("response body")
        .to_bytes();
    serde_json::from_slice(&body).unwrap_or_else(|error| {
        panic!(
            "json response ({status}): {error}; body: {}",
            String::from_utf8_lossy(&body)
        )
    })
}

fn response_cookie(resp: &Response) -> String {
    resp.headers()
        .get(header::SET_COOKIE)
        .expect("set-cookie")
        .to_str()
        .expect("ascii cookie")
        .split(';')
        .next()
        .expect("cookie pair")
        .to_owned()
}

async fn setup_and_login(app: &ContractApp) -> (String, String) {
    let status = request(app, "GET", "/api/v1/auth/setup-status", None, None).await;
    assert_eq!(status.status(), StatusCode::OK);
    assert_eq!(json(status).await["setup_needed"], true);

    let wrong = request(
        app,
        "POST",
        "/api/v1/auth/setup/verify",
        Some(r#"{"token":"wrong"}"#),
        None,
    )
    .await;
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(json(wrong).await["code"], "SETUP_TOKEN_INVALID");

    let token = app.setup_token.as_ref().expect("setup token");
    let verified = request(
        app,
        "POST",
        "/api/v1/auth/setup/verify",
        Some(&serde_json::json!({ "token": token }).to_string()),
        None,
    )
    .await;
    assert_eq!(verified.status(), StatusCode::NO_CONTENT);
    let setup_cookie = response_cookie(&verified);
    for method in ["GET", "PUT"] {
        let body =
            (method == "PUT").then_some(r#"{"registration_enabled":true,"metrics_auth":false}"#);
        assert_eq!(
            request(
                app,
                method,
                "/api/v1/config/instance",
                body,
                Some(&setup_cookie)
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED,
            "Setup authorization cannot authenticate management routes"
        );
    }
    let config = request(
        app,
        "GET",
        "/api/v1/auth/setup/config",
        None,
        Some(&setup_cookie),
    )
    .await;
    assert_eq!(config.status(), StatusCode::OK);
    let config = json(config).await;
    assert!(config["data_dir"]["value"].is_string());
    assert_eq!(config["s3"]["configured"], false);
    match app.backend {
        Backend::Sqlite => assert_eq!(config["state"], "database_ready"),
        Backend::Postgres => assert_eq!(config["database"]["backend"]["value"], "postgresql"),
    }

    let first_body = match app.backend {
        Backend::Sqlite => {
            r#"{"username":"admin","password":"admin-password-1","database_backend":"sqlite"}"#
        }
        Backend::Postgres => r#"{"username":"admin","password":"admin-password-1"}"#,
    };
    let second_body = match app.backend {
        Backend::Sqlite => {
            r#"{"username":"second","password":"second-password-2","database_backend":"sqlite"}"#
        }
        Backend::Postgres => r#"{"username":"second","password":"second-password-2"}"#,
    };
    let (first, second) = tokio::join!(
        request(
            app,
            "POST",
            "/api/v1/auth/setup/complete",
            Some(first_body),
            Some(&setup_cookie),
        ),
        request(
            app,
            "POST",
            "/api/v1/auth/setup/complete",
            Some(second_body),
            Some(&setup_cookie),
        )
    );
    if first.status() != StatusCode::CREATED && second.status() != StatusCode::CREATED {
        panic!(
            "setup did not complete: first={}, second={}",
            json(first).await,
            json(second).await
        );
    }
    let (created, rejected) = if first.status() == StatusCode::CREATED {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(created.status(), StatusCode::CREATED);
    assert_eq!(rejected.status(), StatusCode::NOT_FOUND);
    assert_eq!(json(rejected).await["code"], "NOT_FOUND");
    let winner = json(created).await["username"]
        .as_str()
        .expect("created username")
        .to_owned();

    let status = request(app, "GET", "/api/v1/auth/setup-status", None, None).await;
    assert_eq!(json(status).await["setup_needed"], false);
    let reopened = request(
        app,
        "POST",
        "/api/v1/auth/setup/complete",
        Some(first_body),
        Some(&setup_cookie),
    )
    .await;
    assert_eq!(reopened.status(), StatusCode::NOT_FOUND);
    assert_eq!(json(reopened).await["code"], "NOT_FOUND");

    let password = if winner == "admin" {
        "admin-password-1"
    } else {
        "second-password-2"
    };

    let login = request(
        app,
        "POST",
        "/api/v1/auth/login",
        Some(&serde_json::json!({ "username": winner, "password": password }).to_string()),
        None,
    )
    .await;
    assert_eq!(login.status(), StatusCode::OK);
    (response_cookie(&login), winner)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_postgres_connection_keeps_setup_open_for_a_sqlite_retry() {
    let app = ContractApp::unselected().await;
    let token = app.setup_token.as_ref().expect("setup token");
    let verified = request(
        &app,
        "POST",
        "/api/v1/auth/setup/verify",
        Some(&serde_json::json!({ "token": token }).to_string()),
        None,
    )
    .await;
    let setup_cookie = response_cookie(&verified);
    let failed = request(
        &app,
        "POST",
        "/api/v1/auth/setup/database",
        Some(r#"{"database_backend":"postgresql","postgres":{"host":"127.0.0.1","port":1,"database":"missing","username":"app","password":"secret","tls":"disable"}}"#),
        Some(&setup_cookie),
    )
    .await;
    assert_eq!(failed.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(json(failed).await["code"], "VALIDATION_FAILED");
    let status = request(&app, "GET", "/api/v1/auth/setup-status", None, None).await;
    assert_eq!(json(status).await["setup_needed"], true);

    let prepared = request(
        &app,
        "POST",
        "/api/v1/auth/setup/database",
        Some(r#"{"database_backend":"sqlite"}"#),
        Some(&setup_cookie),
    )
    .await;
    assert_eq!(prepared.status(), StatusCode::OK);
    let retried = request(
        &app,
        "POST",
        "/api/v1/auth/setup/complete",
        Some(r#"{"username":"admin","password":"admin-password-1","database_backend":"sqlite"}"#),
        Some(&setup_cookie),
    )
    .await;
    assert_eq!(retried.status(), StatusCode::CREATED);
}

async fn run_contract_suite(mut app: ContractApp) {
    platform::platform_contract(&app).await;

    // Public auth status, protected route, Agent registration validation and
    // the unified API 404 all run before setup and exercise different route
    // classes without relying on backend internals.
    let setup_status = request(&app, "GET", "/api/v1/auth/setup-status", None, None).await;
    assert_eq!(setup_status.status(), StatusCode::OK);
    assert_eq!(json(setup_status).await["setup_needed"], true);

    let pre_setup_login = request(
        &app,
        "POST",
        "/api/v1/auth/login",
        Some(r#"{"username":"pre-setup-user","password":"wrong-password"}"#),
        None,
    )
    .await;
    assert_eq!(pre_setup_login.status(), StatusCode::UNAUTHORIZED);

    let protected = request(&app, "GET", "/api/v1/projects", None, None).await;
    assert_eq!(protected.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(json(protected).await["code"], "UNAUTHORIZED");

    let agent = request(&app, "POST", "/api/v1/agent/register", Some("{}"), None).await;
    assert_eq!(agent.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(json(agent).await["code"], "UNAUTHORIZED");

    let missing = request(&app, "GET", "/api/v1/contract-does-not-exist", None, None).await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(json(missing).await["code"], "NOT_FOUND");

    let (cookie, winner) = setup_and_login(&app).await;
    platform::security_contract(&app, &cookie).await;
    let winner_password = if winner == "admin" {
        "admin-password-1"
    } else {
        "second-password-2"
    };

    let wrong_login = request(
        &app,
        "POST",
        "/api/v1/auth/login",
        Some(r#"{"username":"admin","password":"wrong-password"}"#),
        None,
    )
    .await;
    assert_eq!(wrong_login.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(json(wrong_login).await["code"], "UNAUTHORIZED");

    let me = request(&app, "GET", "/api/v1/auth/me", None, Some(&cookie)).await;
    assert_eq!(me.status(), StatusCode::OK);
    assert_eq!(json(me).await["username"], winner);

    let unauthenticated_users = request(&app, "GET", "/api/v1/users", None, None).await;
    assert_eq!(unauthenticated_users.status(), StatusCode::UNAUTHORIZED);

    let csrf_rejected = request_with_same_origin(
        &app,
        "POST",
        "/api/v1/users",
        Some(r#"{"username":"csrf-must-not-exist","password":"password-123"}"#),
        Some(&cookie),
        false,
    )
    .await;
    assert_eq!(csrf_rejected.status(), StatusCode::FORBIDDEN);

    let viewer_body = r#"{"username":"contract-viewer","password":"viewer-password-1"}"#;
    let viewer = request(
        &app,
        "POST",
        "/api/v1/users",
        Some(viewer_body),
        Some(&cookie),
    )
    .await;
    assert_eq!(viewer.status(), StatusCode::CREATED);
    assert_eq!(json(viewer).await["is_admin"], false);

    let duplicate = request(
        &app,
        "POST",
        "/api/v1/users",
        Some(viewer_body),
        Some(&cookie),
    )
    .await;
    assert_eq!(duplicate.status(), StatusCode::CONFLICT);

    let viewer_login = request(
        &app,
        "POST",
        "/api/v1/auth/login",
        Some(r#"{"username":"contract-viewer","password":"viewer-password-1"}"#),
        None,
    )
    .await;
    assert_eq!(viewer_login.status(), StatusCode::OK);
    let viewer_cookie = response_cookie(&viewer_login);
    let forbidden_users = request(&app, "GET", "/api/v1/users", None, Some(&viewer_cookie)).await;
    assert_eq!(forbidden_users.status(), StatusCode::FORBIDDEN);

    let password_changed = request(
        &app,
        "POST",
        "/api/v1/auth/password",
        Some(
            &serde_json::json!({
                "current_password": winner_password,
                "new_password": "winner-password-new",
            })
            .to_string(),
        ),
        Some(&cookie),
    )
    .await;
    assert_eq!(password_changed.status(), StatusCode::NO_CONTENT);

    let old_password = request(
        &app,
        "POST",
        "/api/v1/auth/login",
        Some(&serde_json::json!({ "username": winner, "password": winner_password }).to_string()),
        None,
    )
    .await;
    assert_eq!(old_password.status(), StatusCode::UNAUTHORIZED);
    let new_password = request(
        &app,
        "POST",
        "/api/v1/auth/login",
        Some(
            &serde_json::json!({
                "username": winner,
                "password": "winner-password-new",
            })
            .to_string(),
        ),
        None,
    )
    .await;
    assert_eq!(new_password.status(), StatusCode::OK);
    let logout_cookie = response_cookie(&new_password);
    let logout = request(
        &app,
        "POST",
        "/api/v1/auth/logout",
        None,
        Some(&logout_cookie),
    )
    .await;
    assert_eq!(logout.status(), StatusCode::NO_CONTENT);
    let logged_out = request(&app, "GET", "/api/v1/auth/me", None, Some(&logout_cookie)).await;
    assert_eq!(logged_out.status(), StatusCode::UNAUTHORIZED);

    let smtp_secret = "smtp-contract-secret";
    let smtp = request(
        &app,
        "PUT",
        "/api/v1/config/smtp",
        Some(
            &serde_json::json!({
                "host": "smtp.example.com",
                "port": 587,
                "username": "mailer",
                "tls": "starttls",
                "from_address": "ci@example.com",
                "password": smtp_secret,
            })
            .to_string(),
        ),
        Some(&cookie),
    )
    .await;
    assert_eq!(smtp.status(), StatusCode::OK);
    let smtp = json(smtp).await;
    assert_eq!(smtp["configured"], true);
    assert_eq!(smtp["config"]["password_set"], true);
    assert!(!smtp.to_string().contains(smtp_secret));

    let smtp_read = request(&app, "GET", "/api/v1/config/smtp", None, Some(&cookie)).await;
    assert_eq!(smtp_read.status(), StatusCode::OK);
    assert!(!json(smtp_read).await.to_string().contains(smtp_secret));

    let s3 = request(&app, "GET", "/api/v1/config/s3", None, Some(&cookie)).await;
    assert_eq!(s3.status(), StatusCode::OK);
    let s3 = json(s3).await;
    assert_eq!(s3["configured"], true);
    assert_eq!(s3["config"]["endpoint"], "https://s3.contract.invalid");
    assert_eq!(s3["config"]["bucket"], "contract-bucket");
    let s3_dump = s3.to_string();
    assert!(!s3_dump.contains("contract-access-key-sentinel"));
    assert!(!s3_dump.contains("contract-secret-key-sentinel"));
    assert!(!s3_dump.contains("access_key"));
    assert!(!s3_dump.contains("secret_key"));

    let audit = request(&app, "GET", "/api/v1/audit", None, Some(&cookie)).await;
    assert_eq!(audit.status(), StatusCode::OK);
    let audit = json(audit).await;
    assert!(
        audit
            .as_array()
            .expect("audit list")
            .iter()
            .any(|entry| entry["event"] == "user_created"
                && entry["detail"]["username"] == "contract-viewer")
    );
    assert!(
        audit
            .as_array()
            .expect("audit list")
            .iter()
            .any(|entry| entry["event"] == "smtp_config_changed")
    );
    assert!(
        audit
            .as_array()
            .expect("audit list")
            .iter()
            .all(|entry| entry["actor"] != "pre-setup-user")
    );
    assert!(!audit.to_string().contains(smtp_secret));

    let (_scm_fixture, scm_url, scm_head) = bare_git_repository();
    let project = request(
        &app,
        "POST",
        "/api/v1/projects",
        Some(
            &serde_json::json!({
                "name": "contract-project",
                "scm_type": "git",
                "scm_url": scm_url,
                "default_branch": "main",
            })
            .to_string(),
        ),
        Some(&cookie),
    )
    .await;
    assert_eq!(project.status(), StatusCode::CREATED);
    assert_eq!(json(project).await["name"], "contract-project");

    execution::run(&app, &cookie, &viewer_cookie, &winner).await;

    let hidden = request(
        &app,
        "GET",
        "/api/v1/projects/contract-project",
        None,
        Some(&viewer_cookie),
    )
    .await;
    assert_eq!(hidden.status(), StatusCode::NOT_FOUND);

    let invalid_members = request(
        &app,
        "PUT",
        "/api/v1/projects/contract-project/members",
        Some(
            r#"[{"username":"contract-viewer","role":"viewer"},{"username":"contract-viewer","role":"runner"}]"#,
        ),
        Some(&cookie),
    )
    .await;
    assert_eq!(invalid_members.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let members = request(
        &app,
        "PUT",
        "/api/v1/projects/contract-project/members",
        Some(r#"[{"username":"contract-viewer","role":"viewer"}]"#),
        Some(&cookie),
    )
    .await;
    assert_eq!(members.status(), StatusCode::OK);
    assert_eq!(json(members).await[0]["role"], "viewer");

    let visible = request(
        &app,
        "GET",
        "/api/v1/projects/contract-project",
        None,
        Some(&viewer_cookie),
    )
    .await;
    assert_eq!(visible.status(), StatusCode::OK);
    assert_eq!(json(visible).await["effective_role"], "viewer");

    let viewer_update = request(
        &app,
        "PATCH",
        "/api/v1/projects/contract-project",
        Some(r#"{"scm_url":"https://example.com/forbidden"}"#),
        Some(&viewer_cookie),
    )
    .await;
    assert_eq!(viewer_update.status(), StatusCode::FORBIDDEN);

    let viewer_secret = request(
        &app,
        "PUT",
        "/api/v1/projects/contract-project/secrets/DEPLOY_TOKEN",
        Some(r#"{"value":"must-not-persist"}"#),
        Some(&viewer_cookie),
    )
    .await;
    assert_eq!(viewer_secret.status(), StatusCode::FORBIDDEN);

    let secret_value = "contract-secret-plaintext";
    let secret = request(
        &app,
        "PUT",
        "/api/v1/projects/contract-project/secrets/DEPLOY_TOKEN",
        Some(&serde_json::json!({ "value": secret_value }).to_string()),
        Some(&cookie),
    )
    .await;
    assert_eq!(secret.status(), StatusCode::NO_CONTENT);
    let overwrite = request(
        &app,
        "PUT",
        "/api/v1/projects/contract-project/secrets/DEPLOY_TOKEN",
        Some(r#"{"value":"replacement-secret"}"#),
        Some(&cookie),
    )
    .await;
    assert_eq!(overwrite.status(), StatusCode::NO_CONTENT);
    let secrets = request(
        &app,
        "GET",
        "/api/v1/projects/contract-project/secrets",
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(secrets.status(), StatusCode::OK);
    let secrets = json(secrets).await;
    assert_eq!(secrets, serde_json::json!([{ "name": "DEPLOY_TOKEN" }]));
    assert!(!secrets.to_string().contains(secret_value));

    let pipeline = serde_json::json!({
        "name": "contract-pipeline",
        "stages": [{
            "name": "build",
            "jobs": [{
                "name": "compile",
                "steps": [{"type": "shell", "config": {"command": "echo ok"}}]
            }]
        }]
    });
    let pipeline = request(
        &app,
        "PUT",
        "/api/v1/projects/contract-project/pipelines/contract-pipeline",
        Some(&pipeline.to_string()),
        Some(&cookie),
    )
    .await;
    assert_eq!(pipeline.status(), StatusCode::OK);

    let favorite = request(
        &app,
        "PUT",
        "/api/v1/user/pipeline-favorites/contract-project/contract-pipeline",
        None,
        Some(&viewer_cookie),
    )
    .await;
    assert_eq!(favorite.status(), StatusCode::NO_CONTENT);
    let favorites = request(
        &app,
        "GET",
        "/api/v1/user/pipeline-favorites",
        None,
        Some(&viewer_cookie),
    )
    .await;
    assert_eq!(favorites.status(), StatusCode::OK);
    assert_eq!(json(favorites).await[0]["pipeline"], "contract-pipeline");

    let favorite_removed = request(
        &app,
        "DELETE",
        "/api/v1/user/pipeline-favorites/contract-project/contract-pipeline",
        None,
        Some(&viewer_cookie),
    )
    .await;
    assert_eq!(favorite_removed.status(), StatusCode::NO_CONTENT);
    let favorites = request(
        &app,
        "GET",
        "/api/v1/user/pipeline-favorites",
        None,
        Some(&viewer_cookie),
    )
    .await;
    assert_eq!(json(favorites).await, serde_json::json!([]));

    let credential = request(
        &app,
        "PUT",
        "/api/v1/projects/contract-project/scm-credential",
        Some(r#"{"username":"git-user","password":"git-secret"}"#),
        Some(&cookie),
    )
    .await;
    assert_eq!(credential.status(), StatusCode::NO_CONTENT);

    let stored_probe = request(
        &app,
        "POST",
        "/api/v1/projects/contract-project/test-connection",
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(stored_probe.status(), StatusCode::OK);
    assert_eq!(json(stored_probe).await["head"], scm_head);

    let branches = request(
        &app,
        "POST",
        "/api/v1/projects/scm-branches",
        Some(&serde_json::json!({ "scm_url": scm_url }).to_string()),
        Some(&cookie),
    )
    .await;
    assert_eq!(branches.status(), StatusCode::OK);
    let branches = json(branches).await;
    assert_eq!(branches["default_branch"], "main");
    assert!(
        branches["branches"]
            .as_array()
            .expect("branch list")
            .iter()
            .any(|branch| branch["name"] == "dev")
    );

    let bad_scm_password = "contract-probe-secret";
    let failed_probe = request(
        &app,
        "POST",
        "/api/v1/projects/scm-probe",
        Some(
            &serde_json::json!({
                "scm_type": "git",
                "scm_url": scm_url.join("missing.git"),
                "username": "contract-probe-user",
                "password": bad_scm_password,
            })
            .to_string(),
        ),
        Some(&cookie),
    )
    .await;
    assert_eq!(failed_probe.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let failed_probe = json(failed_probe).await.to_string();
    assert!(!failed_probe.contains("contract-probe-user"));
    assert!(!failed_probe.contains(bad_scm_password));

    let updated = request(
        &app,
        "PATCH",
        "/api/v1/projects/contract-project",
        Some(r#"{"scm_url":"https://example.com/updated"}"#),
        Some(&cookie),
    )
    .await;
    assert_eq!(updated.status(), StatusCode::OK);
    assert_eq!(
        json(updated).await["scm_url"],
        "https://example.com/updated"
    );

    let deleted_secret = request(
        &app,
        "DELETE",
        "/api/v1/projects/contract-project/secrets/DEPLOY_TOKEN",
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(deleted_secret.status(), StatusCode::NO_CONTENT);

    let members = request(
        &app,
        "PUT",
        "/api/v1/projects/contract-project/members",
        Some("[]"),
        Some(&cookie),
    )
    .await;
    assert_eq!(members.status(), StatusCode::OK);
    assert_eq!(json(members).await, serde_json::json!([]));
    let hidden_after_member_removal = request(
        &app,
        "GET",
        "/api/v1/projects/contract-project",
        None,
        Some(&viewer_cookie),
    )
    .await;
    assert_eq!(hidden_after_member_removal.status(), StatusCode::NOT_FOUND);

    let slice_audit = request(&app, "GET", "/api/v1/audit", None, Some(&cookie)).await;
    assert_eq!(slice_audit.status(), StatusCode::OK);
    let slice_audit = json(slice_audit).await;
    let slice_audit_dump = slice_audit.to_string();
    for event in [
        "project_created",
        "member_roles_changed",
        "secret_created",
        "secret_overwritten",
        "secret_deleted",
        "scm_credential_set",
    ] {
        assert!(
            slice_audit
                .as_array()
                .expect("audit list")
                .iter()
                .any(|entry| entry["event"] == event),
            "missing audit event {event}"
        );
    }
    assert!(!slice_audit_dump.contains(secret_value));
    assert!(!slice_audit_dump.contains("replacement-secret"));
    assert!(!slice_audit_dump.contains("git-secret"));

    let queued_build = request(
        &app,
        "POST",
        "/api/v1/projects/contract-project/pipelines/contract-pipeline/builds",
        Some("{}"),
        Some(&cookie),
    )
    .await;
    assert_eq!(queued_build.status(), StatusCode::ACCEPTED);
    let blocked_delete = request(
        &app,
        "DELETE",
        "/api/v1/projects/contract-project",
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(blocked_delete.status(), StatusCode::CONFLICT);
    let cancelled_build = request(
        &app,
        "POST",
        "/api/v1/projects/contract-project/pipelines/contract-pipeline/builds/1/cancel",
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(cancelled_build.status(), StatusCode::ACCEPTED);

    let deleted = request(
        &app,
        "DELETE",
        "/api/v1/projects/contract-project",
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(deleted.status(), StatusCode::ACCEPTED);
    assert_eq!(json(deleted).await["scope"], "project");
    let deletion_jobs = request(
        &app,
        "GET",
        "/api/v1/project-deletions",
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(deletion_jobs.status(), StatusCode::OK);
    assert_eq!(
        json(deletion_jobs).await["items"][0]["project_name"],
        "contract-project"
    );
    let frozen = request(
        &app,
        "GET",
        "/api/v1/projects/contract-project",
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(frozen.status(), StatusCode::NOT_FOUND);

    let deletion_audit = request(&app, "GET", "/api/v1/audit", None, Some(&cookie)).await;
    assert_eq!(deletion_audit.status(), StatusCode::OK);
    assert!(
        json(deletion_audit)
            .await
            .as_array()
            .expect("audit list")
            .iter()
            .any(|entry| entry["event"] == "project_deletion_requested")
    );

    // Agent-token endpoint: create an Agent through the protected admin route,
    // then exercise the public one-time registration-code exchange.
    let created_agent = request(
        &app,
        "POST",
        "/api/v1/agents",
        Some(r#"{"name":"contract-agent"}"#),
        Some(&cookie),
    )
    .await;
    assert_eq!(created_agent.status(), StatusCode::CREATED);
    let created_agent = json(created_agent).await;
    let register_code = created_agent["register_code"]
        .as_str()
        .expect("registration code");
    let exchanged = request(
        &app,
        "POST",
        "/api/v1/agent/register",
        Some(
            &serde_json::json!({
                "name": "contract-agent",
                "register_code": register_code,
            })
            .to_string(),
        ),
        None,
    )
    .await;
    assert_eq!(exchanged.status(), StatusCode::OK);
    let exchanged = json(exchanged).await;
    let agent_token = exchanged["token"].as_str().expect("Agent token");
    assert!(agent_token.starts_with("sisa_"));
    transfer::run(&app, &cookie, &viewer_cookie, agent_token).await;
    instance_settings::run(&mut app, &cookie, &viewer_cookie, agent_token).await;
    smtp::run(&mut app, &cookie, &viewer_cookie, agent_token).await;
    artifact_transfer_settings::run(&mut app, &cookie, &viewer_cookie, agent_token).await;

    let backup_admin = request(
        &app,
        "POST",
        "/api/v1/users",
        Some(r#"{"username":"contract-backup-admin","password":"backup-password-1","is_admin":true}"#),
        Some(&cookie),
    )
    .await;
    assert_eq!(backup_admin.status(), StatusCode::CREATED);

    // Both requests must pass authentication before either handler can delete
    // the caller's session. The gated bodies make the race exercise the
    // repository's last-admin serialization rather than middleware timing.
    let body_barrier = Arc::new(tokio::sync::Barrier::new(2));
    let disable_winner_path = format!("/api/v1/users/{winner}");
    let (disable_winner, disable_backup) = tokio::join!(
        concurrent_disable_request(&app, &disable_winner_path, &cookie, body_barrier.clone(),),
        concurrent_disable_request(
            &app,
            "/api/v1/users/contract-backup-admin",
            &cookie,
            body_barrier,
        )
    );
    let statuses = [disable_winner.status(), disable_backup.status()];
    assert_eq!(
        statuses
            .iter()
            .filter(|status| **status == StatusCode::OK)
            .count(),
        1
    );
    assert_eq!(
        statuses
            .iter()
            .filter(|status| **status == StatusCode::PRECONDITION_FAILED)
            .count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_rest_contract_baseline() {
    let _metrics = CONTRACT_METRICS.lock().await;
    run_contract_suite(ContractApp::sqlite().await).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires SISYPHUS_TEST_POSTGRES_* connection fields and a disposable database"]
async fn postgres_rest_contract_baseline() {
    let _metrics = CONTRACT_METRICS.lock().await;
    let Some(app) = ContractApp::postgres().await else {
        eprintln!("PostgreSQL contract skipped: SISYPHUS_TEST_POSTGRES_* is not configured");
        return;
    };
    run_contract_suite(app).await;
}
