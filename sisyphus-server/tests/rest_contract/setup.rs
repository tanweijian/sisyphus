use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_completion_requires_preparation_before_validating_connection_or_storage() {
    let app = ContractApp::unselected().await;
    let verified = request(
        &app,
        "POST",
        "/api/v1/auth/setup/verify",
        Some(&serde_json::json!({"token": app.setup_token}).to_string()),
        None,
    )
    .await;
    let cookie = response_cookie(&verified);
    let premature = request(&app, "POST", "/api/v1/auth/setup/complete",
        Some(r#"{"username":"owner","password":"owner-password","database_backend":"postgresql","postgres":{"host":"127.0.0.1","port":1,"database":"missing","username":"app","password":"secret","tls":"disable"},"retention_days":0}"#), Some(&cookie)).await;
    assert_eq!(premature.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(json(premature).await["message"], "请先初始化数据库");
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
    assert_eq!(view["state"], "unselected");
    assert!(
        !app._postgres_dir
            .as_ref()
            .unwrap()
            .path()
            .join("sisyphus.db")
            .exists()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_preparation_is_authorized_retryable_and_completion_is_single_winner() {
    let app = ContractApp::unselected().await;
    let data = app._postgres_dir.as_ref().unwrap().path();
    let choice = r#"{"database_backend":"sqlite"}"#;
    let unauthorized = request(
        &app,
        "POST",
        "/api/v1/auth/setup/database",
        Some(choice),
        None,
    )
    .await;
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    assert!(!data.join("sisyphus.db").exists());
    let verified = request(
        &app,
        "POST",
        "/api/v1/auth/setup/verify",
        Some(&serde_json::json!({"token": app.setup_token}).to_string()),
        None,
    )
    .await;
    let cookie = response_cookie(&verified);
    rustls::crypto::ring::default_provider()
        .install_default()
        .ok();
    let premature = request(&app, "POST", "/api/v1/auth/setup/complete",
        Some(r#"{"username":"owner","password":"owner-password","database_backend":"sqlite","s3":{"endpoint":"http://127.0.0.1:1","region":"us-east-1","bucket":"artifacts","access_key_id":"key","secret_access_key":"secret"}}"#),
        Some(&cookie)).await;
    assert_eq!(premature.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(json(premature).await["message"], "请先初始化数据库");
    assert!(!data.join("sisyphus.db").exists());
    let csrf = request_with_same_origin(
        &app,
        "POST",
        "/api/v1/auth/setup/database",
        Some(choice),
        Some(&cookie),
        false,
    )
    .await;
    assert_eq!(csrf.status(), StatusCode::FORBIDDEN);
    assert!(!data.join("sisyphus.db").exists());

    // A filesystem failure at the real database target must not report readiness.
    fs::create_dir(data.join("sisyphus.db")).unwrap();
    let failed = request(
        &app,
        "POST",
        "/api/v1/auth/setup/database",
        Some(choice),
        Some(&cookie),
    )
    .await;
    assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let view = request(
        &app,
        "GET",
        "/api/v1/auth/setup/config",
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(json(view).await["state"], "preparation_failed");
    assert_eq!(
        json(request(&app, "GET", "/api/v1/auth/setup-status", None, None).await).await,
        serde_json::json!({"setup_needed": true})
    );
    fs::remove_dir(data.join("sisyphus.db")).unwrap();
    // A schema collision forces the real migrator to fail, independently of
    // connection and file-permission failures.
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(data.join("sisyphus.db"))
        .create_if_missing(true);
    let fixture = sqlx::SqlitePool::connect_with(options).await.unwrap();
    sqlx::query("CREATE TABLE users (fixture INTEGER)")
        .execute(&fixture)
        .await
        .unwrap();
    let migration_failed = request(
        &app,
        "POST",
        "/api/v1/auth/setup/database",
        Some(choice),
        Some(&cookie),
    )
    .await;
    assert_eq!(migration_failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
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
    sqlx::query("DROP TABLE users")
        .execute(&fixture)
        .await
        .unwrap();
    fixture.close().await;
    for _ in 0..2 {
        let prepared = request(
            &app,
            "POST",
            "/api/v1/auth/setup/database",
            Some(choice),
            Some(&cookie),
        )
        .await;
        assert_eq!(prepared.status(), StatusCode::OK);
        let view = json(prepared).await;
        assert_eq!(view["state"], "database_ready");
        assert_eq!(view["database"]["backend"]["editable"], false);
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
    let switched = request(
        &app,
        "POST",
        "/api/v1/auth/setup/database",
        Some(r#"{"database_backend":"postgresql"}"#),
        Some(&cookie),
    )
    .await;
    assert_eq!(switched.status(), StatusCode::UNPROCESSABLE_ENTITY);
    // A rejected retry must not discard the successfully prepared database.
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

    let body = r#"{"username":"owner","password":"owner-password"}"#;
    let invalid = request(
        &app,
        "POST",
        "/api/v1/auth/setup/complete",
        Some(r#"{"username":"owner","password":"owner-password","retention_days":0}"#),
        Some(&cookie),
    )
    .await;
    assert_eq!(invalid.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let pool =
        sqlx::SqlitePool::connect(&format!("sqlite://{}", data.join("sisyphus.db").display()))
            .await
            .unwrap();
    sqlx::query("CREATE TRIGGER reject_first_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT, 'audit failure'); END").execute(&pool).await.unwrap();
    let failed = request(
        &app,
        "POST",
        "/api/v1/auth/setup/complete",
        Some(body),
        Some(&cookie),
    )
    .await;
    assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        json(request(&app, "GET", "/api/v1/auth/setup-status", None, None).await).await["setup_needed"],
        true
    );
    assert_eq!(
        request(&app, "POST", "/api/v1/auth/login", Some(body), None)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    sqlx::query("DROP TRIGGER reject_first_audit")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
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
        ),
    );
    let mut statuses = [first.status().as_u16(), second.status().as_u16()];
    statuses.sort();
    assert_eq!(statuses, [201, 404]);
    let login = request(&app, "POST", "/api/v1/auth/login", Some(body), None).await;
    assert_eq!(login.status(), StatusCode::OK);
    let session = response_cookie(&login);
    let audit = json(request(&app, "GET", "/api/v1/audit", None, Some(&session)).await).await;
    assert_eq!(
        audit
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["event"] == "user_created")
            .count(),
        1
    );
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
        StatusCode::NOT_FOUND
    );
}
