use super::*;

fn directories(config: PathBuf, data: PathBuf) -> sisyphus_server::directories::Directories {
    sisyphus_server::directories::Directories {
        config,
        data,
        config_source: sisyphus_server::config::ConfigSource::Default,
        data_source: sisyphus_server::config::ConfigSource::Default,
    }
}

/// Real PostgreSQL, exercised through the same composed Router as SQLite.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires an empty SISYPHUS_TEST_POSTGRES_* database"]
async fn postgres_database_first_preparation_recovers_and_completes_once() {
    rustls::crypto::ring::default_provider()
        .install_default()
        .ok();
    let connection = postgres_connection().expect("PostgreSQL fixture");
    let mut app = ContractApp::unselected().await;
    app.backend = Backend::Postgres;
    let path = app._postgres_dir.as_ref().unwrap().path().to_path_buf();
    let verified = request(
        &app,
        "POST",
        "/api/v1/auth/setup/verify",
        Some(&serde_json::json!({"token": app.setup_token}).to_string()),
        None,
    )
    .await;
    let cookie = response_cookie(&verified);
    let choice = serde_json::json!({"database_backend":"postgresql", "postgres": {
        "host":connection.host, "port":connection.port, "database":connection.database,
        "username":connection.username, "password":connection.password, "tls":connection.tls
    }});
    let failed_choice = {
        let mut bad = choice.clone();
        bad["postgres"]["password"] = "wrong-password".into();
        bad
    };
    let failed = request(
        &app,
        "POST",
        "/api/v1/auth/setup/database",
        Some(&failed_choice.to_string()),
        Some(&cookie),
    )
    .await;
    assert_eq!(failed.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!json(failed).await.to_string().contains("wrong-password"));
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
    assert!(!path.join("sisyphus.db").exists());

    // Force failure at the real atomic config replacement, after migration.
    sisyphus_server::security::ensure_master_key(&path.join("master.key")).unwrap();
    #[cfg(windows)]
    {
        let config_path = path.join("config.toml");
        let original_permissions = fs::metadata(&config_path).unwrap().permissions();
        let mut read_only = original_permissions.clone();
        read_only.set_readonly(true);
        fs::set_permissions(&config_path, read_only).unwrap();
        let failed = request(
            &app,
            "POST",
            "/api/v1/auth/setup/database",
            Some(&choice.to_string()),
            Some(&cookie),
        )
        .await;
        fs::set_permissions(&config_path, original_permissions).unwrap();
        assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            json(
                request(
                    &app,
                    "GET",
                    "/api/v1/auth/setup/config",
                    None,
                    Some(&cookie)
                )
                .await
            )
            .await["state"],
            "preparation_failed"
        );
        assert!(!path.join("installation.id").exists());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if Command::new("id").arg("-u").output().unwrap().stdout != b"0\n" {
            let original_permissions = fs::metadata(&path).unwrap().permissions();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o500)).unwrap();
            let failed = request(
                &app,
                "POST",
                "/api/v1/auth/setup/database",
                Some(&choice.to_string()),
                Some(&cookie),
            )
            .await;
            fs::set_permissions(&path, original_permissions).unwrap();
            assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(
                json(
                    request(
                        &app,
                        "GET",
                        "/api/v1/auth/setup/config",
                        None,
                        Some(&cookie)
                    )
                    .await
                )
                .await["state"],
                "preparation_failed"
            );
            assert!(!path.join("installation.id").exists());
        }
    }

    for _ in 0..2 {
        let prepared = request(
            &app,
            "POST",
            "/api/v1/auth/setup/database",
            Some(&choice.to_string()),
            Some(&cookie),
        )
        .await;
        assert_eq!(
            prepared.status(),
            StatusCode::OK,
            "{}",
            json(prepared).await
        );
        let view = json(prepared).await;
        assert_eq!(view["state"], "database_ready");
        assert_eq!(view["database"]["backend"]["value"], "postgresql");
        assert_eq!(
            view["database"]["postgres"]["host"]["value"],
            connection.host
        );
        assert_eq!(
            view["database"]["postgres"]["port"]["value"],
            connection.port
        );
        assert_eq!(view["database"]["postgres"]["password"]["configured"], true);
        assert_eq!(view["database"]["postgres"]["host"]["editable"], false);
        assert!(!view.to_string().contains(&connection.password));
    }
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/v1/auth/login",
            Some(r#"{"username":"owner","password":"owner-password"}"#),
            None
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    // Preparation binds the database to this data directory before any admin exists.
    let other = common::test_tempdir::tempdir().unwrap();
    write_postgres_config(other.path(), &connection);
    let foreign = Config::load(
        directories(other.path().to_path_buf(), other.path().to_path_buf()),
        Overrides::default(),
        Overrides::default(),
    )
    .unwrap();
    assert!(postgres::test_router(foreign).await.is_err());
    // Dropping the Router releases its real database instance lock.
    app.router = Router::new();
    let config = Config::load(
        directories(path.clone(), path.clone()),
        Overrides::default(),
        Overrides::default(),
    )
    .unwrap();
    (app.router, app.setup_token) = postgres::test_router(config).await.unwrap();
    assert_eq!(
        request(
            &app,
            "GET",
            "/api/v1/auth/setup/config",
            None,
            Some(&cookie)
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    let verified = request(
        &app,
        "POST",
        "/api/v1/auth/setup/verify",
        Some(&serde_json::json!({"token": app.setup_token}).to_string()),
        None,
    )
    .await;
    let cookie = response_cookie(&verified);
    assert_eq!(
        json(
            request(
                &app,
                "GET",
                "/api/v1/auth/setup/config",
                None,
                Some(&cookie)
            )
            .await
        )
        .await["state"],
        "database_ready"
    );
    let body = r#"{"username":"owner","password":"owner-password","retention_days":14}"#;
    let original = fs::read(path.join("config.toml")).unwrap();
    app.seed_execution_history("CREATE FUNCTION reject_first_audit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'first audit failure'; END $$").await;
    app.seed_execution_history("CREATE TRIGGER reject_first_audit BEFORE INSERT ON audit_log FOR EACH ROW EXECUTE FUNCTION reject_first_audit()").await;
    let failed = request(
        &app,
        "POST",
        "/api/v1/auth/setup/complete",
        Some(body),
        Some(&cookie),
    )
    .await;
    assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(fs::read(path.join("config.toml")).unwrap(), original);
    assert_eq!(
        json(request(&app, "GET", "/api/v1/auth/setup-status", None, None).await).await["setup_needed"],
        true
    );
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/v1/auth/login",
            Some(r#"{"username":"owner","password":"owner-password"}"#),
            None
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    app.seed_execution_history("DROP TRIGGER reject_first_audit ON audit_log")
        .await;
    app.seed_execution_history("DROP FUNCTION reject_first_audit()")
        .await;
    let (first, second) = tokio::join!(
        request(
            &app,
            "POST",
            "/api/v1/auth/setup/complete",
            Some(body),
            Some(&cookie)
        ),
        request(
            &app,
            "POST",
            "/api/v1/auth/setup/complete",
            Some(body),
            Some(&cookie)
        )
    );
    assert!(matches!(
        (first.status(), second.status()),
        (StatusCode::CREATED, StatusCode::NOT_FOUND) | (StatusCode::NOT_FOUND, StatusCode::CREATED)
    ));
    let completed = if first.status() == StatusCode::CREATED {
        first
    } else {
        second
    };
    assert_eq!(json(completed).await["restart_required"], false);
    let login = request(
        &app,
        "POST",
        "/api/v1/auth/login",
        Some(r#"{"username":"owner","password":"owner-password"}"#),
        None,
    )
    .await;
    assert_eq!(login.status(), StatusCode::OK);
    let session = response_cookie(&login);
    assert_eq!(
        request(&app, "GET", "/api/v1/projects", None, Some(&session))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        json(request(&app, "GET", "/api/v1/users", None, Some(&session)).await)
            .await
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(!path.join("sisyphus.db").exists());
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
