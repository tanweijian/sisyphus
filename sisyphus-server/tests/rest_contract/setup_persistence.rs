use super::*;

fn directories(config: PathBuf, data: PathBuf) -> sisyphus_server::directories::Directories {
    sisyphus_server::directories::Directories {
        config,
        data,
        config_source: sisyphus_server::config::ConfigSource::Default,
        data_source: sisyphus_server::config::ConfigSource::Default,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startup_controlled_sqlite_is_read_only_and_not_copied_to_file() {
    let dir = common::test_tempdir::tempdir().unwrap();
    let config = Config::load(
        directories(dir.path().join("config"), dir.path().join("data")),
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
    let path = config.config_dir.join("config.toml");
    let before = fs::read(&path).unwrap();
    let (router, setup_token) = postgres::test_router(config).await.unwrap();
    let app = ContractApp {
        backend: Backend::Sqlite,
        router,
        setup_token,
        _sqlite: None,
        _postgres_dir: Some(dir),
    };
    let verified = request(
        &app,
        "POST",
        "/api/v1/auth/setup/verify",
        Some(&serde_json::json!({"token": app.setup_token}).to_string()),
        None,
    )
    .await;
    let cookie = response_cookie(&verified);
    let view = json(
        request(
            &app,
            "GET",
            "/api/v1/auth/setup/config",
            None,
            Some(&cookie),
        )
        .await,
    )
    .await;
    assert_eq!(view["state"], "database_ready");
    assert_eq!(view["database"]["backend"]["source"], "cli");
    assert_eq!(view["database"]["backend"]["editable"], false);
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/v1/auth/setup/database",
            Some(r#"{"database_backend":"postgresql"}"#),
            Some(&cookie)
        )
        .await
        .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/v1/auth/setup/database",
            Some(r#"{"database_backend":"sqlite"}"#),
            Some(&cookie)
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(fs::read(path).unwrap(), before);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn config_save_failure_does_not_survive_as_database_ready_and_can_retry() {
    use std::os::unix::fs::PermissionsExt;
    // Root bypasses filesystem permission bits; don't claim to have tested a
    // permission failure in that environment.
    if Command::new("id").arg("-u").output().unwrap().stdout == b"0\n" {
        eprintln!("skipped permission scenario: running as root");
        return;
    }
    let dir = common::test_tempdir::tempdir().unwrap();
    let config_dir = dir.path().join("config");
    let data_dir = dir.path().join("data");
    let config = Config::load(
        directories(config_dir.clone(), data_dir.clone()),
        Overrides::default(),
        Overrides::default(),
    )
    .unwrap();
    let (router, setup_token) = postgres::test_router(config).await.unwrap();
    let app = ContractApp {
        backend: Backend::Sqlite,
        router,
        setup_token,
        _sqlite: None,
        _postgres_dir: Some(dir),
    };
    let verified = request(
        &app,
        "POST",
        "/api/v1/auth/setup/verify",
        Some(&serde_json::json!({"token": app.setup_token}).to_string()),
        None,
    )
    .await;
    let cookie = response_cookie(&verified);
    fs::set_permissions(&config_dir, fs::Permissions::from_mode(0o500)).unwrap();
    let result = request(
        &app,
        "POST",
        "/api/v1/auth/setup/database",
        Some(r#"{"database_backend":"sqlite"}"#),
        Some(&cookie),
    )
    .await;
    fs::set_permissions(&config_dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(result.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let view = json(
        request(
            &app,
            "GET",
            "/api/v1/auth/setup/config",
            None,
            Some(&cookie),
        )
        .await,
    )
    .await;
    assert_eq!(view["state"], "preparation_failed");
    let reopened = Config::load(
        directories(config_dir, data_dir),
        Overrides::default(),
        Overrides::default(),
    )
    .unwrap();
    assert!(matches!(reopened.database, DatabaseConfig::Unselected));
    let retried = request(
        &app,
        "POST",
        "/api/v1/auth/setup/database",
        Some(r#"{"database_backend":"sqlite"}"#),
        Some(&cookie),
    )
    .await;
    assert_eq!(retried.status(), StatusCode::OK);
    assert_eq!(json(retried).await["state"], "database_ready");
}
