//! Setup S3 review, validation, persistence, and restart at the public router seam.

mod common;

use axum::http::StatusCode;
use sisyphus_server::config::{Config, Overrides};
use std::path::Path;

use common::{body_json, req_with_cookie, setup_cookie, test_app_at};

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
    assert_eq!(body_json(corrected).await["restart_required"], false);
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
    let reopened = sisyphus_store::SqliteStore::open(dir.path()).await.unwrap();
    let runtime = reopened.instance_settings().get().await.unwrap().runtime;
    assert_eq!(runtime.log_retention_days, 7);
    assert_eq!(
        runtime.retention_days, 30,
        "log retention is independent of artifact retention"
    );
}
