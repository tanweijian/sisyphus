use super::*;

/// Public infrastructure must use the same contract even before database selection.
#[tokio::test]
async fn unselected_router_exposes_shared_platform_contract() {
    let app = ContractApp::unselected().await;
    platform_contract(&app).await;
}

pub(super) async fn platform_contract(app: &ContractApp) {
    let health = request(app, "GET", "/healthz", None, None).await;
    assert_eq!(health.status(), StatusCode::OK);
    assert_eq!(json(health).await, serde_json::json!({"status":"ok"}));
    for path in ["/api", "/api-no-such-route", "/api/v1/missing"] {
        let response = request(app, "GET", path, None, None).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert_eq!(json(response).await["code"], "NOT_FOUND", "{path}");
    }
    let metrics = request(app, "GET", "/metrics", None, None).await;
    assert_eq!(metrics.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(json(metrics).await["code"], "UNAUTHORIZED");
    let web = app
        ._sqlite
        .as_ref()
        .map(|app| app.web.clone())
        .unwrap_or_else(|| {
            app._postgres_dir
                .as_ref()
                .expect("data directory")
                .path()
                .join("web")
        });
    fs::create_dir_all(web.join("assets")).unwrap();
    fs::write(web.join("index.html"), "<html>contract override</html>").unwrap();
    fs::write(web.join("assets/contract.js"), "window.contract = true;").unwrap();
    for path in [
        "/",
        "/projects/contract-client-route",
        "/%2e%2e/config.toml",
    ] {
        let response = request(app, "GET", path, None, None).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/html; charset=utf-8"
        );
        assert_eq!(
            response.into_body().collect().await.unwrap().to_bytes(),
            "<html>contract override</html>"
        );
    }
    let asset = request(app, "GET", "/assets/contract.js", None, None).await;
    assert_eq!(asset.status(), StatusCode::OK);
    assert_eq!(
        asset.headers()[header::CONTENT_TYPE],
        "text/javascript; charset=utf-8"
    );
    #[cfg(all(debug_assertions, feature = "dev-docs"))]
    {
        let spec = request(app, "GET", "/api-docs/openapi.json", None, None).await;
        assert_eq!(spec.status(), StatusCode::OK);
        assert!(json(spec).await["paths"]["/healthz"].is_object());
        let swagger = request(app, "GET", "/swagger-ui/", None, None).await;
        assert_eq!(swagger.status(), StatusCode::OK);
    }
}

/// Every merged route group keeps authentication before cookie CSRF, and PATs
/// remain exempt. Agent tokens never authenticate user routes (or vice versa).
pub(super) async fn security_contract(app: &ContractApp, cookie: &str) {
    let created = request(
        app,
        "POST",
        "/api/v1/auth/tokens",
        Some(r#"{"name":"router-contract"}"#),
        Some(cookie),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let pat = json(created).await["token"].as_str().unwrap().to_owned();
    for (method, path) in [
        ("POST", "/api/v1/auth/tokens"),
        ("POST", "/api/v1/projects"),
        ("POST", "/api/v1/projects/missing/pipelines/main/builds"),
        ("POST", "/api/v1/agents"),
        ("POST", "/api/v1/upgrade-packages"),
        (
            "DELETE",
            "/api/v1/projects/missing/pipelines/main/builds/1/artifacts/file",
        ),
        ("POST", "/api/v1/log-archives/1/1/lost"),
    ] {
        let anonymous = request_with_same_origin(app, method, path, Some("{}"), None, false).await;
        assert_eq!(
            anonymous.status(),
            StatusCode::UNAUTHORIZED,
            "{method} {path}"
        );
        let csrf =
            request_with_same_origin(app, method, path, Some("{}"), Some(cookie), false).await;
        assert_eq!(csrf.status(), StatusCode::FORBIDDEN, "{method} {path}");
        let bearer = app
            .router
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::AUTHORIZATION, format!("Bearer {pat}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(
            !matches!(
                bearer.status(),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            ),
            "{method} {path}: {}",
            bearer.status()
        );
    }
    for path in [
        "/api/v1/projects/missing/pipelines/main/builds/1/jobs/job/attempts/1/logs/stream",
        "/api/v1/artifact-repository",
        "/api/v1/storage/consistency",
    ] {
        assert_eq!(
            request(app, "GET", path, None, None).await.status(),
            StatusCode::UNAUTHORIZED,
            "{path}"
        );
    }
    let agent_path = "/api/v1/agent/artifacts/1/downloads/job/file";
    assert_eq!(
        request(app, "GET", agent_path, None, Some(cookie))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let denied = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri(agent_path)
                .header(header::AUTHORIZATION, format!("Bearer {pat}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    let metrics = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/metrics")
                .header(header::AUTHORIZATION, format!("Bearer {pat}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(metrics.status(), StatusCode::OK);
}
