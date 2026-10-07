//! The same public build storage contract on SQLite and PostgreSQL.
use super::*;
use axum::response::IntoResponse;

async fn bucket(req: Request<Body>) -> Response {
    if req.method() == "HEAD"
        && req.uri().path() == "/artifacts"
        && req
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("Credential=storage-key/"))
    {
        StatusCode::OK.into_response()
    } else if req.method() == "PUT" {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "<Error><Code>storage-key</Code><Message>storage-private-secret</Message></Error>",
        )
            .into_response()
    } else {
        StatusCode::FORBIDDEN.into_response()
    }
}

async fn run(mut app: ContractApp) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let task = common::BackgroundTask(tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(axum::routing::any(bucket)))
            .await
            .unwrap();
    }));
    let (admin, _) = setup_and_login(&app).await;
    let uri = "/api/v1/config/s3";
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/v1/users",
            Some(r#"{"username":"storage-reader","password":"reader-password","is_admin":false}"#),
            Some(&admin)
        )
        .await
        .status(),
        StatusCode::CREATED
    );
    let reader = request(
        &app,
        "POST",
        "/api/v1/auth/login",
        Some(r#"{"username":"storage-reader","password":"reader-password"}"#),
        None,
    )
    .await;
    assert_eq!(reader.status(), StatusCode::OK);
    let reader = response_cookie(&reader);
    for method in ["GET", "PUT"] {
        assert_eq!(
            request(&app, method, uri, None, Some(&reader))
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    let token = json(
        request(
            &app,
            "POST",
            "/api/v1/auth/tokens",
            Some(r#"{"name":"storage-settings"}"#),
            Some(&admin),
        )
        .await,
    )
    .await;
    for method in ["GET", "PUT"] {
        let response = app
            .router
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header(
                        header::AUTHORIZATION,
                        format!("Bearer {}", token["token"].as_str().unwrap()),
                    )
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(if method == "PUT" {
                        r#"{"build_data_backend":"local","s3":null}"#
                    } else {
                        ""
                    }))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "admin PAT needs no cookie CSRF header"
        );
    }
    for method in ["GET", "PUT"] {
        assert_eq!(
            request(&app, method, uri, None, None).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        request_with_same_origin(
            &app,
            "PUT",
            uri,
            Some(r#"{"build_data_backend":"local","s3":null}"#),
            Some(&admin),
            false
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    let draft = serde_json::json!({"build_data_backend":"local", "s3": {
        "endpoint":endpoint,"region":"us-east-1","bucket":"artifacts","prefix":"prod","path_style":true,"ca_path":null,
        "access_key_id":"storage-key","secret_access_key":"storage-private-secret"
    }});
    let response = request(&app, "PUT", uri, Some(&draft.to_string()), Some(&admin)).await;
    let status = response.status();
    let saved = json(response).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["saved"]["s3"]["bucket"], "artifacts");
    assert_eq!(saved["effective"]["s3"], serde_json::Value::Null);
    assert_eq!(saved["restart_required"], true);
    let serialized = saved.to_string();
    let probe = request(
        &app,
        "POST",
        "/api/v1/config/s3/test-connection",
        Some(&draft.to_string()),
        Some(&admin),
    )
    .await;
    assert_eq!(probe.status(), StatusCode::OK);
    let probe = json(probe).await;
    assert_eq!(probe["ok"], false);
    assert!(!probe.to_string().contains("storage-key"));
    assert!(!probe.to_string().contains("storage-private-secret"));
    assert!(!serialized.contains("storage-key"));
    assert!(!serialized.contains("storage-private-secret"));
    assert_eq!(
        json(request(&app, "GET", uri, None, Some(&admin)).await).await,
        saved
    );

    // Unknown keys can themselves contain a pasted secret; JSON diagnostics
    // must never repeat them to the caller.
    let mut malformed = draft.clone();
    malformed["s3"]["storage-private-secret"] = true.into();
    let rejected = request(&app, "PUT", uri, Some(&malformed.to_string()), Some(&admin)).await;
    assert_eq!(rejected.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        !json(rejected)
            .await
            .to_string()
            .contains("storage-private-secret")
    );

    for (field, bad) in [
        ("endpoint", "http://credential-in-url:private@127.0.0.1"),
        ("bucket", "bad/bucket"),
        ("ca_path", "missing-ca-file.pem"),
        ("access_key_id", "wrong-key"),
    ] {
        let mut invalid = draft.clone();
        invalid["s3"][field] = bad.into();
        let rejected = request(&app, "PUT", uri, Some(&invalid.to_string()), Some(&admin)).await;
        assert_eq!(rejected.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            !json(rejected)
                .await
                .to_string()
                .contains("storage-private-secret")
        );
        assert_eq!(
            json(request(&app, "GET", uri, None, Some(&admin)).await).await,
            saved
        );
    }

    let mut kept = draft.clone();
    kept["s3"].as_object_mut().unwrap().remove("access_key_id");
    kept["s3"]
        .as_object_mut()
        .unwrap()
        .remove("secret_access_key");
    kept["build_data_backend"] = "s3".into();
    app.reject_settings_audit(true).await;
    assert_eq!(
        request(&app, "PUT", uri, Some(&kept.to_string()), Some(&admin))
            .await
            .status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(
        json(request(&app, "GET", uri, None, Some(&admin)).await).await,
        saved
    );
    app.reject_settings_audit(false).await;
    assert_eq!(
        request(&app, "PUT", uri, Some(&kept.to_string()), Some(&admin))
            .await
            .status(),
        StatusCode::OK
    );
    let unchanged =
        json(request(&app, "GET", "/api/v1/config/instance", None, Some(&admin)).await).await;
    assert_eq!(unchanged["saved"]["registration_enabled"], false);

    let restarted = app.restarted_router().await;
    app.router = restarted;
    let applied = json(request(&app, "GET", uri, None, Some(&admin)).await).await;
    assert_eq!(applied["restart_required"], false);
    assert_eq!(applied["saved"], applied["effective"]);
    assert_eq!(applied["effective"]["build_data_backend"], "s3");
    // Even without current references, the immutable S3 snapshot can still
    // create more builds before restart. Changing its identity must be staged
    // through an applied local default first.
    let mut premature_identity = kept.clone();
    premature_identity["s3"]["prefix"] = "another-instance".into();
    assert_eq!(
        request(
            &app,
            "PUT",
            uri,
            Some(&premature_identity.to_string()),
            Some(&admin)
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    let mut same = draft.clone();
    same["build_data_backend"] = "s3".into();
    let repeated = request(&app, "PUT", uri, Some(&same.to_string()), Some(&admin)).await;
    assert_eq!(repeated.status(), StatusCode::OK);
    assert_eq!(json(repeated).await["restart_required"], false);
    let mut rotated = same.clone();
    rotated["s3"]["secret_access_key"] = "replacement-secret".into();
    assert_eq!(
        json(request(&app, "PUT", uri, Some(&rotated.to_string()), Some(&admin)).await).await["restart_required"],
        true
    );
    assert_eq!(
        json(request(&app, "PUT", uri, Some(&same.to_string()), Some(&admin)).await).await["restart_required"],
        false
    );
    // An in-flight S3 build already binds the backend even before uploading.
    app.seed_execution_history("INSERT INTO projects (name, scm_type, scm_url, created_at, updated_at) VALUES ('storage-bound', 'git', 'https://example.test/repo', 0, 0)").await;
    app.seed_execution_history("INSERT INTO builds (project_id, pipeline_name, number, status, trigger, trigger_detail, attempt, snapshot, updated_at, data_backend) VALUES ((SELECT id FROM projects WHERE name = 'storage-bound'), 'release', 1, 'running', 'manual', '{}', 1, '{}', 0, 's3')").await;
    let cleared = request(
        &app,
        "PUT",
        uri,
        Some(r#"{"build_data_backend":"local","s3":null}"#),
        Some(&admin),
    )
    .await;
    assert_eq!(cleared.status(), StatusCode::CONFLICT);
    let mut conflicting = kept.clone();
    conflicting["s3"]["prefix"] = "another-instance".into();
    assert_eq!(
        request(
            &app,
            "PUT",
            uri,
            Some(&conflicting.to_string()),
            Some(&admin)
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        json(request(&app, "GET", uri, None, Some(&admin)).await).await,
        applied
    );
    let audit = json(request(&app, "GET", "/api/v1/audit", None, Some(&admin)).await)
        .await
        .to_string();
    assert!(!audit.contains("storage-private-secret"));
    assert!(!audit.contains("storage-key"));
    drop(task);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_storage_settings_keep_credentials_and_apply_on_restart() {
    run(ContractApp::sqlite().await).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires disposable PostgreSQL"]
async fn postgres_storage_settings_keep_credentials_and_apply_on_restart() {
    run(ContractApp::postgres()
        .await
        .expect("PostgreSQL configuration"))
    .await;
}

async fn setup_storage(mut app: ContractApp) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let _task = common::BackgroundTask(tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(axum::routing::any(bucket)))
            .await
            .unwrap();
    }));
    let verify = request(
        &app,
        "POST",
        "/api/v1/auth/setup/verify",
        Some(&serde_json::json!({"token":app.setup_token}).to_string()),
        None,
    )
    .await;
    assert_eq!(verify.status(), StatusCode::NO_CONTENT);
    let grant = response_cookie(&verify);
    if matches!(app.backend, Backend::Sqlite) {
        assert_eq!(
            request(
                &app,
                "POST",
                "/api/v1/auth/setup/database",
                Some(r#"{"database_backend":"sqlite"}"#),
                Some(&grant)
            )
            .await
            .status(),
            StatusCode::OK
        );
    }
    let mut body = serde_json::json!({"username":"owner","password":"owner-password", "build_data_backend":"local","s3": {
        "endpoint":endpoint,"region":"us-east-1","bucket":"artifacts","prefix":"prod","access_key_id":"storage-key","secret_access_key":"storage-private-secret"
    }});
    body["s3"]["access_key_id"] = "wrong-key".into();
    let invalid = request(
        &app,
        "POST",
        "/api/v1/auth/setup/complete",
        Some(&body.to_string()),
        Some(&grant),
    )
    .await;
    assert_eq!(invalid.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        !json(invalid)
            .await
            .to_string()
            .contains("storage-private-secret")
    );
    assert_eq!(
        json(request(&app, "GET", "/api/v1/auth/setup-status", None, None).await).await["setup_needed"],
        true
    );
    body["s3"]["access_key_id"] = "storage-key".into();
    let completed = request(
        &app,
        "POST",
        "/api/v1/auth/setup/complete",
        Some(&body.to_string()),
        Some(&grant),
    )
    .await;
    assert_eq!(completed.status(), StatusCode::CREATED);
    assert_eq!(json(completed).await["restart_required"], false);
    let login = request(
        &app,
        "POST",
        "/api/v1/auth/login",
        Some(r#"{"username":"owner","password":"owner-password"}"#),
        None,
    )
    .await;
    assert_eq!(
        login.status(),
        StatusCode::OK,
        "{}",
        if login.status() != StatusCode::OK {
            json(login).await.to_string()
        } else {
            String::new()
        }
    );
    let cookie = response_cookie(&login);
    let applied = json(request(&app, "GET", "/api/v1/config/s3", None, Some(&cookie)).await).await;
    assert_eq!(applied["saved"], applied["effective"]);
    assert_eq!(applied["effective"]["s3"]["bucket"], "artifacts");
    assert_eq!(applied["effective"]["build_data_backend"], "local");
    assert_eq!(applied["configured"], true);
    let dir = app._postgres_dir.as_ref().unwrap().path();
    let file = fs::read_to_string(dir.join("config.toml")).unwrap();
    assert!(!file.contains("storage-private-secret"));
    assert!(!file.contains("storage-key"));
    assert!(!file.contains("[storage.s3]"));
    app.router = app.restarted_router().await;
    assert_eq!(
        json(request(&app, "GET", "/api/v1/config/s3", None, Some(&cookie)).await).await,
        applied
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_setup_storage_is_encrypted_and_effective_without_restart() {
    setup_storage(ContractApp::unselected().await).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires disposable PostgreSQL"]
async fn postgres_setup_storage_is_encrypted_and_effective_without_restart() {
    setup_storage(
        ContractApp::postgres()
            .await
            .expect("PostgreSQL configuration"),
    )
    .await;
}
