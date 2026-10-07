//! Artifact settings share one Router contract across the two databases.
use super::*;

const SETTINGS: &str = "/api/v1/config/artifact-transfer";

pub(super) async fn run(app: &mut ContractApp, admin: &str, viewer: &str, agent: &str) {
    let response = request(app, "GET", SETTINGS, None, Some(admin)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let initial = json(response).await;
    assert_eq!(initial["saved"]["single_file_limit"], 10737418240_u64);
    assert_eq!(initial["saved"]["task_limit"], 21474836480_u64);
    assert_eq!(initial["saved"], initial["effective"]);
    assert_eq!(initial["restart_required"], false);
    let limits = serde_json::json!({"single_file_limit":4,"task_limit":6,"multipart_threshold":1,"multipart_part_size":5242880,"copy_object_limit":1,"copy_part_size":5242880});
    let body = limits.to_string();
    for method in ["GET", "PUT"] {
        let payload = (method == "PUT").then_some(body.as_str());
        assert_eq!(
            request(app, method, SETTINGS, payload, None).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            request(app, method, SETTINGS, payload, Some(viewer))
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
        let req = Request::builder()
            .method(method)
            .uri(SETTINGS)
            .header(header::AUTHORIZATION, format!("Bearer {agent}"))
            .body(Body::from(body.clone()))
            .unwrap();
        assert_eq!(
            app.router.clone().oneshot(req).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        request_with_same_origin(app, "PUT", SETTINGS, Some(&body), Some(admin), false)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let other_paths = [
        "/api/v1/config/instance",
        "/api/v1/config/smtp",
        "/api/v1/config/s3",
    ];
    let mut other_values = Vec::new();
    for path in other_paths {
        other_values.push(json(request(app, "GET", path, None, Some(admin)).await).await);
    }
    let response = request(app, "PUT", SETTINGS, Some(&body), Some(admin)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let saved = json(response).await;
    assert_eq!(saved["saved"], limits);
    assert_eq!(saved["effective"], initial["effective"]);
    assert_eq!(
        saved["pending_restart"],
        serde_json::json!([
            "single_file_limit",
            "task_limit",
            "multipart_threshold",
            "multipart_part_size",
            "copy_object_limit",
            "copy_part_size"
        ])
    );
    for (path, previous) in other_paths.into_iter().zip(other_values) {
        assert_eq!(
            json(request(app, "GET", path, None, Some(admin)).await).await,
            previous
        );
    }
    assert_eq!(
        request(app, "PUT", SETTINGS, Some(&body), Some(admin))
            .await
            .status(),
        StatusCode::OK
    );
    app.reject_settings_audit(true).await;
    assert_eq!(
        request(
            app,
            "PUT",
            SETTINGS,
            Some(&initial["saved"].to_string()),
            Some(admin)
        )
        .await
        .status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    app.reject_settings_audit(false).await;
    for (field, value) in [
        ("single_file_limit", serde_json::json!(7)),
        ("task_limit", serde_json::json!(0)),
        ("task_limit", serde_json::json!(9007199254740992_u64)),
        ("multipart_threshold", serde_json::json!(5368709121_u64)),
        ("multipart_part_size", serde_json::json!(5242879)),
        ("copy_object_limit", serde_json::json!(-1)),
        ("copy_part_size", serde_json::json!(5368709121_u64)),
        ("single_file_limit", serde_json::json!(1.5)),
        ("task_limit", serde_json::json!("6")),
        ("extra", serde_json::json!(1)),
    ] {
        let mut invalid = limits.clone();
        invalid[field] = value;
        assert_eq!(
            request(
                app,
                "PUT",
                SETTINGS,
                Some(&invalid.to_string()),
                Some(admin)
            )
            .await
            .status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "{invalid}"
        );
    }
    let mut missing = limits.clone();
    missing.as_object_mut().unwrap().remove("copy_part_size");
    assert_eq!(
        request(
            app,
            "PUT",
            SETTINGS,
            Some(&missing.to_string()),
            Some(admin)
        )
        .await
        .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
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
    let changes: Vec<_> = audit
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["detail"]["group"] == "artifact_transfer")
        .collect();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["detail"]["before"], initial["saved"]);
    assert_eq!(changes[0]["detail"]["after"], limits);
    upload_restart_contract(app, admin, agent, &limits, &initial["saved"]).await;
}

async fn upload_restart_contract(
    app: &mut ContractApp,
    admin: &str,
    agent: &str,
    limits: &serde_json::Value,
    defaults: &serde_json::Value,
) {
    assert_eq!(request(app, "POST", "/api/v1/projects", Some(r#"{"name":"quota-project","scm_type":"git","scm_url":"https://example.com/quota.git","default_branch":"main"}"#), Some(admin)).await.status(), StatusCode::CREATED);
    let pipeline = "/api/v1/projects/quota-project/pipelines/quota-contract";
    let definition = serde_json::json!({"name":"quota-contract","stages":[{"name":"main","jobs":[
        {"name":"before","steps":[{"type":"shell","config":{"command":"echo before"}}],"artifact_uploads":[{"name":"large","path":"large"}]},
        {"name":"after","steps":[{"type":"shell","config":{"command":"echo after"}}],"artifact_uploads":[{"name":"a","path":"a"},{"name":"b","path":"b"},{"name":"c","path":"c"}]}
    ]}]});
    assert_eq!(
        request(
            app,
            "PUT",
            pipeline,
            Some(&definition.to_string()),
            Some(admin)
        )
        .await
        .status(),
        StatusCode::OK
    );
    let builds = format!("{pipeline}/builds");
    assert_eq!(
        request(app, "POST", &builds, Some("{}"), Some(admin))
            .await
            .status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        request(
            app,
            "POST",
            &format!("{builds}/1/cancel"),
            None,
            Some(admin)
        )
        .await
        .status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        request(
            app,
            "POST",
            &format!("{builds}/1/rerun"),
            Some(r#"{"mode":"from_failed"}"#),
            Some(admin)
        )
        .await
        .status(),
        StatusCode::ACCEPTED
    );
    app.seed_execution_history("UPDATE jobs SET agent_id = (SELECT id FROM agents WHERE name = 'contract-agent'), status = 'succeeded', finished_at = 1000 WHERE build_id IN (SELECT id FROM builds WHERE pipeline_name = 'quota-contract')").await;
    app.seed_execution_history("UPDATE builds SET status = 'succeeded', finished_at = 1000 WHERE pipeline_name = 'quota-contract'").await;
    let detail = json(request(app, "GET", &format!("{builds}/1"), None, Some(admin)).await).await;
    let jobs = detail["stages"][0]["jobs"].as_array().unwrap();
    let before = jobs.iter().find(|job| job["name"] == "before").unwrap()["id"]
        .as_i64()
        .unwrap();
    let after = jobs.iter().find(|job| job["name"] == "after").unwrap()["id"]
        .as_i64()
        .unwrap();
    // Saving a 4-byte cap has no effect on this running process.
    assert_eq!(
        upload(app, agent, before, "large", "1234567")
            .await
            .status(),
        StatusCode::CREATED
    );
    app.router = app.restarted_router().await;
    assert_eq!(
        upload(app, agent, after, "c", "12345").await.status(),
        StatusCode::UNPROCESSABLE_ENTITY,
        "the reassembled process must enforce the saved single-file quota"
    );
    assert_eq!(
        upload(app, agent, after, "a", "1234").await.status(),
        StatusCode::CREATED
    );
    assert_eq!(
        upload(app, agent, after, "b", "123").await.status(),
        StatusCode::UNPROCESSABLE_ENTITY,
        "4 + 3 exceeds the saved job quota of 6"
    );
    assert_eq!(
        upload(app, agent, after, "b", "12").await.status(),
        StatusCode::CREATED
    );
    assert_eq!(
        upload(app, agent, after, "a", "12345").await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let preserved = request(
        app,
        "GET",
        &format!("{builds}/1/artifacts/a"),
        None,
        Some(admin),
    )
    .await;
    assert_eq!(preserved.status(), StatusCode::OK);
    assert_eq!(
        preserved.into_body().collect().await.unwrap().to_bytes(),
        "1234",
        "a rejected replacement preserves the previous body"
    );
    let reloaded = json(request(app, "GET", SETTINGS, None, Some(admin)).await).await;
    assert_eq!(reloaded["effective"], *limits);
    assert_eq!(reloaded["saved"], *limits);
    assert_eq!(reloaded["pending_restart"], serde_json::json!([]));
    assert_eq!(reloaded["restart_required"], false);
    // A PAT may save without cookie CSRF, and a restored value clears pending state.
    let token = json(
        request(
            app,
            "POST",
            "/api/v1/auth/tokens",
            Some(r#"{"name":"artifact-transfer-settings"}"#),
            Some(admin),
        )
        .await,
    )
    .await;
    let req = Request::builder()
        .method("PUT")
        .uri(SETTINGS)
        .header(
            header::AUTHORIZATION,
            format!("Bearer {}", token["token"].as_str().unwrap()),
        )
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(defaults.to_string()))
        .unwrap();
    assert_eq!(
        app.router.clone().oneshot(req).await.unwrap().status(),
        StatusCode::OK
    );
    let restored =
        json(request(app, "PUT", SETTINGS, Some(&limits.to_string()), Some(admin)).await).await;
    assert_eq!(restored["restart_required"], false);
}

async fn upload(
    app: &ContractApp,
    agent: &str,
    job: i64,
    name: &str,
    body: &'static str,
) -> axum::response::Response {
    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/agent/artifacts/{job}/{name}"))
        .header(header::AUTHORIZATION, format!("Bearer {agent}"))
        .body(Body::from(body))
        .unwrap();
    app.router.clone().oneshot(req).await.unwrap()
}
