//! Instance settings use the same public Router contract for both databases.

use super::*;

const SETTINGS: &str = "/api/v1/config/instance";
const ENABLED: &str = r#"{"registration_enabled":true,"metrics_auth":false}"#;

pub(super) async fn run(app: &mut ContractApp, admin: &str, viewer: &str, agent_token: &str) {
    for method in ["GET", "PUT"] {
        let body = (method == "PUT").then_some(ENABLED);
        assert_eq!(
            request(app, method, SETTINGS, body, None).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            request(app, method, SETTINGS, body, Some(viewer))
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    let viewer_pat = json(
        request(
            app,
            "POST",
            "/api/v1/auth/tokens",
            Some(r#"{"name":"settings-denied"}"#),
            Some(viewer),
        )
        .await,
    )
    .await;
    for method in ["GET", "PUT"] {
        for (token, expected) in [
            (viewer_pat["token"].as_str().unwrap(), StatusCode::FORBIDDEN),
            (agent_token, StatusCode::UNAUTHORIZED),
        ] {
            let req = Request::builder()
                .method(method)
                .uri(SETTINGS)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(if method == "PUT" { ENABLED } else { "" }))
                .unwrap();
            assert_eq!(
                app.router.clone().oneshot(req).await.unwrap().status(),
                expected
            );
        }
    }
    let initial = request(app, "GET", SETTINGS, None, Some(admin)).await;
    assert_eq!(initial.status(), StatusCode::OK);
    let initial = json(initial).await;
    assert_eq!(
        initial["saved"],
        serde_json::json!({"registration_enabled":false,"metrics_auth":true})
    );
    assert_eq!(initial["saved"], initial["effective"]);
    assert_eq!(initial["restart_required"], false);

    assert_eq!(
        request_with_same_origin(app, "PUT", SETTINGS, Some(ENABLED), Some(admin), false)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let saved = request(app, "PUT", SETTINGS, Some(ENABLED), Some(admin)).await;
    assert_eq!(saved.status(), StatusCode::OK);
    let saved = json(saved).await;
    assert_eq!(
        saved["saved"],
        serde_json::json!({"registration_enabled":true,"metrics_auth":false})
    );
    assert_eq!(saved["effective"], initial["effective"]);
    assert_eq!(
        saved["pending_restart"],
        serde_json::json!(["registration_enabled", "metrics_auth"])
    );
    assert_eq!(saved["restart_required"], true);
    assert_eq!(
        json(request(app, "GET", SETTINGS, None, Some(admin)).await).await,
        saved
    );
    // Idempotent save and an audit-write failure must not create extra change
    // events; the failure must also preserve both previously saved values.
    assert_eq!(
        request(app, "PUT", SETTINGS, Some(ENABLED), Some(admin))
            .await
            .status(),
        StatusCode::OK
    );
    app.reject_settings_audit(true).await;
    let defaults = initial["saved"].to_string();
    assert_eq!(
        request(app, "PUT", SETTINGS, Some(&defaults), Some(admin))
            .await
            .status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    app.reject_settings_audit(false).await;
    assert_eq!(
        json(request(app, "GET", SETTINGS, None, Some(admin)).await).await,
        saved
    );

    for invalid in [
        r#"{"registration_enabled":"yes","metrics_auth":false}"#,
        r#"{"registration_enabled":true}"#,
        r#"{"registration_enabled":true,"metrics_auth":false,"extra":1}"#,
    ] {
        assert_eq!(
            request(app, "PUT", SETTINGS, Some(invalid), Some(admin))
                .await
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    assert_eq!(
        json(request(app, "GET", SETTINGS, None, Some(admin)).await).await,
        saved
    );
    let audit = json(
        request(
            app,
            "GET",
            "/api/v1/audit?event=instance_settings_changed",
            None,
            Some(admin),
        )
        .await,
    )
    .await;
    let entries = audit.as_array().expect("audit entries");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["detail"]["before"], initial["saved"]);
    assert_eq!(entries[0]["detail"]["after"], saved["saved"]);

    let register = r#"{"username":"settings-before-restart","password":"settings-password-1"}"#;
    assert_eq!(
        request(app, "POST", "/api/v1/auth/register", Some(register), None)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(app, "GET", "/metrics", None, None).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let agent_request = Request::builder()
        .uri(SETTINGS)
        .header(header::AUTHORIZATION, format!("Bearer {agent_token}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.router
            .clone()
            .oneshot(agent_request)
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    let restarted = app.restarted_router().await;
    app.router = restarted.clone();
    let reloaded = restarted
        .clone()
        .oneshot(
            Request::builder()
                .uri(SETTINGS)
                .header(header::COOKIE, admin)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        reloaded.status(),
        StatusCode::OK,
        "session survives restart"
    );
    let reloaded = json(reloaded).await;
    assert_eq!(reloaded["saved"], saved["saved"]);
    assert_eq!(reloaded["effective"], saved["saved"]);
    assert_eq!(reloaded["restart_required"], false);
    assert_eq!(reloaded["pending_restart"], serde_json::json!([]));
    let registered = restarted
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/register")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(register))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(registered.status(), StatusCode::CREATED);
    assert_eq!(json(registered).await["is_admin"], false);
    let metrics = restarted
        .clone()
        .oneshot(
            Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(metrics.status(), StatusCode::OK);
    assert!(
        metrics.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/plain")
    );

    // Restore the defaults via an admin PAT, with no same-origin header. The
    // current running snapshot still stays enabled until the next restart.
    let token = json(
        request(
            app,
            "POST",
            "/api/v1/auth/tokens",
            Some(r#"{"name":"instance-settings"}"#),
            Some(admin),
        )
        .await,
    )
    .await;
    let bearer = format!("Bearer {}", token["token"].as_str().unwrap());
    assert_eq!(
        restarted
            .clone()
            .oneshot(
                Request::builder()
                    .uri(SETTINGS)
                    .header(header::AUTHORIZATION, &bearer)
                    .body(Body::empty())
                    .unwrap()
            )
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let reset = restarted
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(SETTINGS)
                .header(header::AUTHORIZATION, &bearer)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"registration_enabled":false,"metrics_auth":true}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reset.status(), StatusCode::OK);
    assert_eq!(json(reset).await["restart_required"], true);
    assert_eq!(
        restarted
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/metrics")
                    .body(Body::empty())
                    .unwrap()
            )
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    drop(restarted);
    let reset_router = app.restarted_router().await;
    app.router = reset_router.clone();
    assert_eq!(
        reset_router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/metrics")
                    .body(Body::empty())
                    .unwrap()
            )
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        reset_router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/register")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"username":"settings-disabled","password":"settings-password-1"}"#
                    ))
                    .unwrap()
            )
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
}
