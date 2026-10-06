//! Setup S3 review, validation, persistence, and restart at the public router seam.

mod common;

use axum::http::{Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use sisyphus_server::Server;
use sisyphus_server::config::{Config, Overrides};
use std::path::Path;

use common::{body_json, req_with_cookie, setup_cookie, test_app_at, test_app_from_state};

async fn bucket(req: Request<axum::body::Body>) -> Response {
    let authorized = req
        .headers()
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("Credential=key/"));
    if req.method() == Method::HEAD && req.uri().path() == "/artifacts" && authorized {
        StatusCode::OK.into_response()
    } else {
        StatusCode::FORBIDDEN.into_response()
    }
}

async fn mock_bucket() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().fallback(any(bucket)))
            .await
            .unwrap();
    });
    format!("http://{address}")
}

fn repo_dir() -> common::test_tempdir::TempDir {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    common::test_tempdir::tempdir_in(target).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn build_data_backend_requires_s3_and_can_be_corrected_before_setup_completes() {
    let dir = repo_dir();
    let app = test_app_at(dir.path()).await;
    let cookie = setup_cookie(&app).await;
    let described = body_json(
        req_with_cookie(
            &app,
            "GET",
            "/api/v1/auth/setup/config",
            None,
            Some(&cookie),
        )
        .await,
    )
    .await;
    assert_eq!(described["build_data_backend"]["value"], "local");
    assert_eq!(described["build_data_backend"]["source"], "default");
    assert_eq!(described["build_data_backend"]["editable"], true);

    let invalid = req_with_cookie(
        &app,
        "POST",
        "/api/v1/auth/setup/complete",
        Some(
            r#"{"username":"owner","password":"owner-password","build_data_backend":"s3"}"#.into(),
        ),
        Some(&cookie),
    )
    .await;
    assert_eq!(invalid.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(app.state.users.setup_needed().await.unwrap());

    let corrected = req_with_cookie(
        &app,
        "POST",
        "/api/v1/auth/setup/complete",
        Some(r#"{"username":"owner","password":"owner-password","build_data_backend":"local","log_retention_days":7}"#.into()),
        Some(&cookie),
    )
    .await;
    assert_eq!(corrected.status(), StatusCode::CREATED);
    assert_eq!(body_json(corrected).await["restart_required"], true);
    drop(app);

    let restarted = Config::load(
        sisyphus_server::directories::Directories {
            config: dir.path().to_path_buf(),
            data: dir.path().to_path_buf(),
            config_source: sisyphus_server::config::ConfigSource::Default,
            data_source: sisyphus_server::config::ConfigSource::Default,
        },
        Overrides::default(),
        Overrides::default(),
    )
    .unwrap();
    assert_eq!(
        restarted.build_data_backend,
        sisyphus_server::config::LogArchiveBackend::Local
    );
    assert_eq!(restarted.log_retention_days, 7);
    assert_eq!(
        restarted.retention_days, 30,
        "log retention is independent of artifact retention"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_and_environment_backend_settings_are_read_only_and_never_persisted_by_setup() {
    let dir = repo_dir();
    let env = Overrides {
        build_data_backend: Some("local".into()),
        log_retention_days: Some("11".into()),
        ..Overrides::default()
    };
    let cli = Overrides {
        log_retention_days: Some("13".into()),
        ..Overrides::default()
    };
    let config = Config::load(
        sisyphus_server::directories::Directories {
            config: dir.path().to_path_buf(),
            data: dir.path().to_path_buf(),
            config_source: sisyphus_server::config::ConfigSource::Default,
            data_source: sisyphus_server::config::ConfigSource::Default,
        },
        cli,
        env,
    )
    .unwrap();
    let pool = common::sqlite::migrated_pool(dir.path()).await.unwrap();
    let key = sisyphus_server::security::ensure_master_key(&config.master_key_path).unwrap();
    let state = Server::from_persistence(
        sisyphus_store::SqliteStore::from_database(
            sisyphus_storage::database::SqliteDatabase::from_pool(pool),
        ),
        dir.path().to_path_buf(),
        false,
        key,
        config.poll_interval_minutes,
        config.retention_days,
        config.metrics_auth,
    )
    .await
    .unwrap()
    .with_setup_paths(&config);
    let app = test_app_from_state(state, dir.path());
    let cookie = setup_cookie(&app).await;
    let described = body_json(
        req_with_cookie(
            &app,
            "GET",
            "/api/v1/auth/setup/config",
            None,
            Some(&cookie),
        )
        .await,
    )
    .await;
    assert_eq!(described["build_data_backend"]["value"], "local");
    assert_eq!(described["build_data_backend"]["source"], "environment");
    assert_eq!(described["build_data_backend"]["editable"], false);
    assert_eq!(described["log_retention_days"]["value"], 13);
    assert_eq!(described["log_retention_days"]["source"], "cli");
    assert_eq!(described["log_retention_days"]["editable"], false);
    let before = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();

    for field in [r#""build_data_backend":"s3""#, r#""log_retention_days":5"#] {
        let body = format!(r#"{{"username":"owner","password":"owner-password",{field}}}"#);
        let rejected = req_with_cookie(
            &app,
            "POST",
            "/api/v1/auth/setup/complete",
            Some(body),
            Some(&cookie),
        )
        .await;
        assert_eq!(rejected.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
    assert!(app.state.users.setup_needed().await.unwrap());
    let persisted = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
    assert_eq!(
        persisted, before,
        "rejected writes must leave the file untouched"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_s3_can_be_retried_then_activates_after_restart() {
    let dir = repo_dir();
    let app = test_app_at(dir.path()).await;
    let cookie = setup_cookie(&app).await;
    let described = body_json(
        req_with_cookie(
            &app,
            "GET",
            "/api/v1/auth/setup/config",
            None,
            Some(&cookie),
        )
        .await,
    )
    .await;
    assert_eq!(described["s3"]["configured"], false);
    assert_eq!(described["s3"]["secret_access_key"]["configured"], false);
    assert!(described["s3"]["secret_access_key"].get("value").is_none());

    let partial = req_with_cookie(
        &app,
        "POST",
        "/api/v1/auth/setup/complete",
        Some(
            r#"{"username":"owner","password":"owner-password","s3":{"bucket":"artifacts"}}"#
                .into(),
        ),
        Some(&cookie),
    )
    .await;
    assert_eq!(partial.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(app.state.users.setup_needed().await.unwrap());
    let before = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
    assert!(!before.contains("bucket = \"artifacts\""));

    let endpoint = mock_bucket().await;
    let unavailable = serde_json::json!({
        "username":"owner", "password":"owner-password",
        "s3":{"endpoint":"http://127.0.0.1:1","region":"us-east-1","bucket":"artifacts","access_key_id":"key","secret_access_key":"private-secret"}
    }).to_string();
    let response = req_with_cookie(
        &app,
        "POST",
        "/api/v1/auth/setup/complete",
        Some(unavailable),
        Some(&cookie),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        !body_json(response)
            .await
            .to_string()
            .contains("private-secret")
    );
    assert!(app.state.users.setup_needed().await.unwrap());

    let valid = serde_json::json!({
        "username":"owner", "password":"owner-password", "build_data_backend":"local",
        "s3":{"endpoint":endpoint,"region":"us-east-1","bucket":"artifacts","access_key_id":"key","secret_access_key":"private-secret"}
    }).to_string();
    let response = req_with_cookie(
        &app,
        "POST",
        "/api/v1/auth/setup/complete",
        Some(valid),
        Some(&cookie),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(body_json(response).await["restart_required"], true);
    let saved = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
    assert!(saved.contains("private-secret"));
    assert!(saved.contains("build_data_backend = \"local\""));
    let legacy = dir.path().join("artifacts/legacy.bin");
    std::fs::write(&legacy, b"legacy").unwrap();
    drop(app);

    let restarted = Config::load(
        sisyphus_server::directories::Directories {
            config: dir.path().to_path_buf(),
            data: dir.path().to_path_buf(),
            config_source: sisyphus_server::config::ConfigSource::Default,
            data_source: sisyphus_server::config::ConfigSource::Default,
        },
        Overrides::default(),
        Overrides::default(),
    )
    .unwrap();
    assert!(restarted.s3.is_some());
    assert_eq!(
        restarted.build_data_backend,
        sisyphus_server::config::LogArchiveBackend::Local
    );
    let pool = common::sqlite::migrated_pool(dir.path()).await.unwrap();
    assert!(
        sisyphus_store::SqliteStore::from_database(
            sisyphus_storage::database::SqliteDatabase::from_pool(pool.clone())
        )
        .prepare_s3(restarted.s3.as_ref())
        .await
        .unwrap()
        .is_some()
    );
    assert_eq!(std::fs::read(&legacy).unwrap(), b"legacy");
    assert!(
        !sisyphus_store::security::users::UserRepo::new(pool)
            .setup_needed()
            .await
            .unwrap()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn partial_environment_override_is_redacted_and_read_only() {
    let dir = repo_dir();
    let endpoint = mock_bucket().await;
    std::fs::create_dir_all(dir.path()).unwrap();
    std::fs::write(dir.path().join("config.toml"), format!(
        "[storage.s3]\nendpoint = '{endpoint}'\nregion = 'us-east-1'\nbucket = 'file-bucket'\naccess_key_id = 'file-key'\nsecret_access_key = 'file-secret'\n"
    )).unwrap();
    let env = Overrides {
        s3_bucket: Some("artifacts".into()),
        s3_access_key_id: Some("key".into()),
        s3_secret_access_key: Some("env-secret".into()),
        ..Overrides::default()
    };
    let config = Config::load(
        sisyphus_server::directories::Directories {
            config: dir.path().to_path_buf(),
            data: dir.path().to_path_buf(),
            config_source: sisyphus_server::config::ConfigSource::Default,
            data_source: sisyphus_server::config::ConfigSource::Default,
        },
        Overrides::default(),
        env,
    )
    .unwrap();
    let pool = common::sqlite::migrated_pool(dir.path()).await.unwrap();
    let key = sisyphus_server::security::ensure_master_key(&config.master_key_path).unwrap();
    let state = Server::from_persistence(
        sisyphus_store::SqliteStore::from_database(
            sisyphus_storage::database::SqliteDatabase::from_pool(pool),
        ),
        dir.path().to_path_buf(),
        false,
        key,
        config.poll_interval_minutes,
        config.retention_days,
        config.metrics_auth,
    )
    .await
    .unwrap()
    .with_setup_paths(&config);
    let app = test_app_from_state(state, dir.path());
    let cookie = setup_cookie(&app).await;
    let response = req_with_cookie(
        &app,
        "GET",
        "/api/v1/auth/setup/config",
        None,
        Some(&cookie),
    )
    .await;
    let body = body_json(response).await;
    assert_eq!(body["s3"]["bucket"]["value"], "artifacts");
    assert_eq!(body["s3"]["bucket"]["source"], "environment");
    assert_eq!(body["s3"]["bucket"]["editable"], false);
    assert_eq!(body["s3"]["region"]["source"], "config_file");
    assert_eq!(body["s3"]["region"]["editable"], true);
    assert_eq!(body["s3"]["secret_access_key"]["configured"], true);
    assert_eq!(body["s3"]["secret_access_key"]["source"], "environment");
    assert!(body["s3"]["secret_access_key"].get("value").is_none());
    assert!(!body.to_string().contains("env-secret"));
    assert!(!format!("{:?}", config).contains("env-secret"));

    let denied = req_with_cookie(&app, "POST", "/api/v1/auth/setup/complete", Some(
        r#"{"username":"owner","password":"owner-password","s3":{"bucket":"other","secret_access_key":"attack"}}"#.into()
    ), Some(&cookie)).await;
    assert_eq!(denied.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(app.state.users.setup_needed().await.unwrap());
    let saved = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
    assert!(!saved.contains("env-secret"));
    assert!(!saved.contains("other"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn existing_s3_objects_block_a_new_backend_identity() {
    let dir = repo_dir();
    Config::load(
        sisyphus_server::directories::Directories {
            config: dir.path().to_path_buf(),
            data: dir.path().to_path_buf(),
            config_source: sisyphus_server::config::ConfigSource::Default,
            data_source: sisyphus_server::config::ConfigSource::Default,
        },
        Overrides::default(),
        Overrides::default(),
    )
    .unwrap();
    let pool = common::sqlite::migrated_pool(dir.path()).await.unwrap();
    let identity = sisyphus_store::object_store::S3BackendIdentity {
        endpoint: "https://old.example.test".into(),
        region: "us-east-1".into(),
        bucket: "old-bucket".into(),
        prefix: "".into(),
    };
    sisyphus_store::object_store::S3IdentityRepo::new(pool.clone())
        .upsert(&identity)
        .await
        .unwrap();
    sqlx::query("INSERT INTO log_archive_publish_candidates (key, job_id, attempt, created_at) VALUES ('orphan', 1, 1, 1)")
        .execute(&pool).await.unwrap();
    let app = test_app_at(dir.path()).await;
    let cookie = setup_cookie(&app).await;
    let endpoint = mock_bucket().await;
    let body = serde_json::json!({
        "username":"owner", "password":"owner-password",
        "s3":{"endpoint":endpoint,"region":"us-east-1","bucket":"artifacts","access_key_id":"key","secret_access_key":"secret"}
    }).to_string();
    let response = req_with_cookie(
        &app,
        "POST",
        "/api/v1/auth/setup/complete",
        Some(body),
        Some(&cookie),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(app.state.users.setup_needed().await.unwrap());
    assert!(
        !std::fs::read_to_string(dir.path().join("config.toml"))
            .unwrap()
            .contains("secret_access_key = \"secret\"")
    );
}
