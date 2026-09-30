//! Identical execution scenarios for SQLite and PostgreSQL, entirely through HTTP.
use super::*;
use serde_json::{Value, json as value};

const PIPELINE: &str = "/api/v1/projects/execution-project/pipelines/release";

async fn call(
    app: &ContractApp,
    cookie: Option<&str>,
    method: &str,
    path: &str,
    body: Option<Value>,
    expected: StatusCode,
) -> Value {
    let body = body.map(|body| body.to_string());
    let response = request(app, method, path, body.as_deref(), cookie).await;
    let status = response.status();
    let result = json(response).await;
    assert_eq!(status, expected, "{method} {path}: {result}");
    result
}

fn definition(stage: &str) -> Value {
    value!({
        "name": "release",
        "parameters": [{"name":"target", "type":"string", "required":true, "default":"x86_64"}],
        "stages": [{"name":stage, "jobs":[{"name":"compile", "steps":[{"type":"shell", "config":{"command":"echo ${target}"}}]}]}]
    })
}

pub(super) async fn run(app: &ContractApp, admin: &str, viewer: &str, operator: &str) {
    let metrics_before = request(app, "GET", "/metrics", None, Some(viewer)).await;
    assert_eq!(metrics_before.status(), StatusCode::OK);
    let metrics_before = String::from_utf8(
        metrics_before
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    let cancelled_before = cancelled_count(&metrics_before);
    call(app, Some(admin), "POST", "/api/v1/projects", Some(value!({"name":"execution-project", "scm_type":"git", "scm_url":"https://example.com/execution.git", "default_branch":"main"})), StatusCode::CREATED).await;
    let builds = format!("{PIPELINE}/builds");
    let triggers = format!("{PIPELINE}/triggers");
    // Resource checks precede spec validation, including when the spec is invalid.
    let missing = call(
        app,
        Some(admin),
        "POST",
        "/api/v1/projects/execution-project/pipelines/missing/triggers",
        Some(value!({"kind":"cron", "cron":{"expr":"invalid"}})),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(missing["message"], "pipeline missing 不存在");
    let initial_audit = call(
        app,
        Some(admin),
        "GET",
        "/api/v1/audit",
        None,
        StatusCode::OK,
    )
    .await;
    for path in [
        PIPELINE,
        builds.as_str(),
        triggers.as_str(),
        "/api/v1/overview",
    ] {
        assert_eq!(
            call(app, None, "GET", path, None, StatusCode::UNAUTHORIZED).await["code"],
            "UNAUTHORIZED"
        );
    }
    let csrf = request_with_same_origin(
        app,
        "PUT",
        PIPELINE,
        Some(&definition("original").to_string()),
        Some(admin),
        false,
    )
    .await;
    assert_eq!(csrf.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        call(
            app,
            Some(viewer),
            "GET",
            PIPELINE,
            None,
            StatusCode::NOT_FOUND
        )
        .await["code"],
        "NOT_FOUND"
    );

    let invalid = call(app, Some(admin), "PUT", PIPELINE, Some(value!({"name":"release", "parameters":[{"name":"missing-default", "type":"string", "required":true}], "stages":[]})), StatusCode::UNPROCESSABLE_ENTITY).await;
    assert_eq!(invalid["code"], "VALIDATION_FAILED");
    assert!(invalid["detail"]["errors"].is_array());
    let saved = call(
        app,
        Some(admin),
        "PUT",
        PIPELINE,
        Some(definition("original")),
        StatusCode::OK,
    )
    .await;
    assert_eq!(saved["revision"], 1);
    assert_eq!(saved["operator"], operator);
    let read = call(app, Some(admin), "GET", PIPELINE, None, StatusCode::OK).await;
    assert_eq!(read["definition"]["stages"][0]["name"], "original");
    assert_eq!(read["revision"], 1);
    let empty = call(
        app,
        Some(admin),
        "GET",
        &format!("{PIPELINE}/stats"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(empty["total_builds"], 0);
    assert_eq!(empty["window"], 0);
    assert_eq!(empty["success_rate"], Value::Null);

    // Concurrent first creation exercises each backend's atomic precondition.
    let once = format!("{PIPELINE}-once");
    let first = || async {
        app.router
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(&once)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, admin)
                    .header("sec-fetch-site", "same-origin")
                    .header(header::IF_NONE_MATCH, "*")
                    .body(Body::from(definition("once").to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
    };
    let (a, b) = tokio::join!(first(), first());
    assert!(matches!(
        (a.status(), b.status()),
        (StatusCode::OK, StatusCode::PRECONDITION_FAILED)
            | (StatusCode::PRECONDITION_FAILED, StatusCode::OK)
    ));
    assert_eq!(
        call(app, Some(admin), "GET", &once, None, StatusCode::OK).await["revision"],
        1
    );

    // A nonmember sees global counters but no private build activity.
    let original = call(
        app,
        Some(admin),
        "POST",
        &builds,
        Some(value!({"params":{"target":"aarch64"}})),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(original["number"], 1);
    assert_eq!(original["attempt"], 1);
    assert_eq!(original["status"], "queued");
    let hidden = call(
        app,
        Some(viewer),
        "GET",
        "/api/v1/overview",
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(hidden["recent_builds"], value!([]));

    let edited = call(
        app,
        Some(admin),
        "PUT",
        PIPELINE,
        Some(definition("edited")),
        StatusCode::OK,
    )
    .await;
    assert_eq!(edited["revision"], 2);
    for _ in 0..2 {
        assert_eq!(
            call(
                app,
                Some(admin),
                "POST",
                &format!("{builds}/1/cancel"),
                None,
                StatusCode::ACCEPTED
            )
            .await["status"],
            "cancelled"
        );
    }
    // Resuming the same number must retain the old build snapshot after editing.
    let resumed = call(
        app,
        Some(admin),
        "POST",
        &format!("{builds}/1/rerun"),
        Some(value!({"mode":"from_failed"})),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(resumed["number"], 1);
    assert_eq!(resumed["attempt"], 2);
    let detail = call(
        app,
        Some(admin),
        "GET",
        &format!("{builds}/1"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(detail["stages"][0]["name"], "original");
    assert_eq!(detail["trigger_by"], operator);
    assert_eq!(detail["stages"][0]["jobs"][0]["status"], "queued");
    let conflict = call(
        app,
        Some(admin),
        "POST",
        &format!("{builds}/1/rerun"),
        Some(value!({"mode":"from_failed"})),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(conflict["code"], "CONFLICT");
    call(
        app,
        Some(admin),
        "POST",
        &format!("{builds}/1/cancel"),
        None,
        StatusCode::ACCEPTED,
    )
    .await;
    let fresh = call(
        app,
        Some(admin),
        "POST",
        &format!("{builds}/1/rerun"),
        Some(value!({"mode":"from_scratch"})),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(fresh["number"], 2);
    assert_eq!(fresh["attempt"], 1);
    assert_eq!(
        call(
            app,
            Some(admin),
            "GET",
            &format!("{builds}/2"),
            None,
            StatusCode::OK
        )
        .await["stages"][0]["name"],
        "edited"
    );
    let page = call(
        app,
        Some(admin),
        "GET",
        &format!("{builds}?page=1&limit=1"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(page["total"], 2);
    assert_eq!(page["items"][0]["number"], 2);
    assert_eq!(
        call(
            app,
            Some(admin),
            "GET",
            &format!("{builds}?status=cancelled"),
            None,
            StatusCode::OK
        )
        .await["total"],
        1
    );
    assert_eq!(
        call(
            app,
            Some(admin),
            "GET",
            &format!("{builds}?status=invalid"),
            None,
            StatusCode::UNPROCESSABLE_ENTITY
        )
        .await["code"],
        "VALIDATION_FAILED"
    );
    let stats = call(
        app,
        Some(admin),
        "GET",
        &format!("{PIPELINE}/stats?window=999"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(stats["window"], 2);
    assert_eq!(stats["terminal_count"], 1);
    assert_eq!(stats["latest_build"]["number"], 2);

    let poll = call(
        app,
        Some(admin),
        "POST",
        &triggers,
        Some(value!({"kind":"poll", "enabled":false})),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(poll["spec"]["interval_minutes"], 5);
    assert_eq!(poll["baseline_commit"], Value::Null);
    app.seed_execution_history("UPDATE triggers SET baseline_commit = 'abc123', last_probe_at = 123456, last_probe_error = 'SCM unavailable' WHERE pipeline_name = 'release' AND kind = 'poll'")
        .await;
    let history = call(
        app,
        Some(admin),
        "GET",
        &format!("{triggers}/poll"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(history["baseline_commit"], "abc123");
    assert_eq!(history["last_probe_at"], 123456);
    assert_eq!(history["last_probe_error"], "SCM unavailable");
    let changed = call(
        app,
        Some(admin),
        "PATCH",
        &format!("{triggers}/poll"),
        Some(value!({"poll":{"interval_minutes":6}})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(changed["baseline_commit"], "abc123");
    assert_eq!(changed["last_probe_at"], 123456);
    assert_eq!(changed["last_probe_error"], "SCM unavailable");
    assert_eq!(changed["spec"]["interval_minutes"], 6);
    assert_eq!(
        call(
            app,
            Some(admin),
            "POST",
            &triggers,
            Some(value!({"kind":"poll"})),
            StatusCode::CONFLICT
        )
        .await["code"],
        "CONFLICT"
    );
    let poll = call(
        app,
        Some(admin),
        "PATCH",
        &format!("{triggers}/poll"),
        Some(value!({"enabled":true, "poll":{"interval_minutes":7}})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(poll["enabled"], true);
    assert_eq!(poll["spec"]["interval_minutes"], 7);
    assert_eq!(poll["baseline_commit"], Value::Null);
    assert_eq!(poll["last_probe_at"], Value::Null);
    assert_eq!(poll["last_probe_error"], Value::Null);
    for body in [
        value!({"poll":{"interval_minutes":0}}),
        value!({"cron":{"expr":"* * * * *"}}),
    ] {
        assert_eq!(
            call(
                app,
                Some(admin),
                "PATCH",
                &format!("{triggers}/poll"),
                Some(body),
                StatusCode::UNPROCESSABLE_ENTITY
            )
            .await["code"],
            "VALIDATION_FAILED"
        );
    }
    assert_eq!(
        call(
            app,
            Some(admin),
            "POST",
            &triggers,
            Some(value!({"kind":"cron", "cron":{"expr":"* * * *"}})),
            StatusCode::UNPROCESSABLE_ENTITY
        )
        .await["code"],
        "VALIDATION_FAILED"
    );
    call(
        app,
        Some(admin),
        "POST",
        &triggers,
        Some(value!({"kind":"cron", "cron":{"expr":"0 2 * * *"}})),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(
        call(app, Some(admin), "GET", &triggers, None, StatusCode::OK)
            .await
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        call(
            app,
            Some(admin),
            "GET",
            &format!("{triggers}/cron"),
            None,
            StatusCode::OK
        )
        .await["spec"]["expr"],
        "0 2 * * *"
    );
    assert_eq!(
        call(
            app,
            Some(admin),
            "GET",
            &format!("{triggers}/unknown"),
            None,
            StatusCode::NOT_FOUND
        )
        .await["code"],
        "NOT_FOUND"
    );
    assert_eq!(
        call(
            app,
            Some(admin),
            "GET",
            "/api/v1/audit",
            None,
            StatusCode::OK
        )
        .await,
        initial_audit,
        "Pipeline and Trigger configuration retain their existing non-security audit semantics"
    );

    call(
        app,
        Some(admin),
        "POST",
        "/api/v1/users",
        Some(value!({"username":"execution-runner", "password":"runner-password-1"})),
        StatusCode::CREATED,
    )
    .await;
    call(app, Some(admin), "PUT", "/api/v1/projects/execution-project/members", Some(value!([
        {"username":"contract-viewer", "role":"viewer"}, {"username":"execution-runner", "role":"runner"}
    ])), StatusCode::OK).await;
    call(app, Some(viewer), "GET", PIPELINE, None, StatusCode::OK).await;
    for (method, path, body) in [
        ("PUT", PIPELINE.to_owned(), Some(definition("forbidden"))),
        ("POST", builds.clone(), None),
        ("POST", format!("{builds}/2/cancel"), None),
        (
            "POST",
            format!("{builds}/2/rerun"),
            Some(value!({"mode":"from_scratch"})),
        ),
        ("GET", triggers.clone(), None),
    ] {
        assert_eq!(
            call(
                app,
                Some(viewer),
                method,
                &path,
                body,
                StatusCode::FORBIDDEN
            )
            .await["code"],
            "FORBIDDEN"
        );
    }
    let login = request(
        app,
        "POST",
        "/api/v1/auth/login",
        Some(r#"{"username":"execution-runner","password":"runner-password-1"}"#),
        None,
    )
    .await;
    assert_eq!(login.status(), StatusCode::OK);
    let runner = response_cookie(&login);
    call(
        app,
        Some(&runner),
        "POST",
        &builds,
        None,
        StatusCode::ACCEPTED,
    )
    .await;
    call(
        app,
        Some(&runner),
        "POST",
        &format!("{builds}/3/cancel"),
        None,
        StatusCode::ACCEPTED,
    )
    .await;
    call(
        app,
        Some(&runner),
        "POST",
        &format!("{builds}/3/rerun"),
        Some(value!({"mode":"from_scratch"})),
        StatusCode::ACCEPTED,
    )
    .await;
    call(
        app,
        Some(&runner),
        "GET",
        &triggers,
        None,
        StatusCode::FORBIDDEN,
    )
    .await;
    let overview = call(
        app,
        Some(viewer),
        "GET",
        "/api/v1/overview",
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(overview["builds_terminal"]["cancelled"], 2);
    assert_eq!(overview["recent_builds"].as_array().unwrap().len(), 4);
    let metrics = request(app, "GET", "/metrics", None, Some(viewer)).await;
    assert_eq!(metrics.status(), StatusCode::OK);
    let metrics = String::from_utf8(
        metrics
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(
        metrics
            .lines()
            .any(|line| line == "sisyphus_agents_total 0"),
        "{metrics}"
    );
    assert!(
        metrics.lines().any(|line| line == "sisyphus_slots_used 0"),
        "{metrics}"
    );
    assert!(
        cancelled_count(&metrics) - cancelled_before == 3,
        "idempotent cancellation counts each actual terminal transition once: {metrics}"
    );

    // Equal activity timestamps retain the existing descending build-number order,
    // even when update timestamps would put these builds in the reverse order.
    app.seed_execution_history("UPDATE builds SET finished_at = 4102444800000, updated_at = 100 - number WHERE pipeline_name = 'release' AND status = 'cancelled'").await;
    let recent = call(
        app,
        Some(admin),
        "GET",
        "/api/v1/overview",
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(recent["recent_builds"][0]["number"], 3);
    assert_eq!(recent["recent_builds"][1]["number"], 1);

    // Parameter overrides are observed via execution, not through a storage read:
    // the default skips this job, whereas aarch64 queues it (including on rerun).
    let parameter_pipeline = "/api/v1/projects/execution-project/pipelines/parameter-check";
    let mut conditional = definition("parameter-check");
    conditional["name"] = value!("parameter-check");
    conditional["stages"][0]["jobs"][0]["when"] = value!("${target} == \"aarch64\"");
    call(
        app,
        Some(admin),
        "PUT",
        parameter_pipeline,
        Some(conditional),
        StatusCode::OK,
    )
    .await;
    let parameter_builds = format!("{parameter_pipeline}/builds");
    call(
        app,
        Some(admin),
        "POST",
        &parameter_builds,
        None,
        StatusCode::ACCEPTED,
    )
    .await;
    // Trigger accepts a queued build; resuming a cancelled build runs the engine
    // synchronously through the same public HTTP workflow on both backends.
    drive_via_rerun(app, admin, &parameter_builds, 1).await;
    let default = call(
        app,
        Some(admin),
        "GET",
        &format!("{parameter_builds}/1"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        default["stages"][0]["jobs"][0]["status"], "skipped",
        "{default}"
    );
    call(
        app,
        Some(admin),
        "POST",
        &format!("{parameter_builds}/1/cancel"),
        None,
        StatusCode::ACCEPTED,
    )
    .await;
    let overridden = call(
        app,
        Some(admin),
        "POST",
        &parameter_builds,
        Some(value!({"params":{"target":"aarch64"}})),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(overridden["status"], "queued");
    drive_via_rerun(app, admin, &parameter_builds, 2).await;
    let detail = call(
        app,
        Some(admin),
        "GET",
        &format!("{parameter_builds}/2"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(detail["stages"][0]["jobs"][0]["status"], "queued");
    call(
        app,
        Some(admin),
        "POST",
        &format!("{parameter_builds}/2/cancel"),
        None,
        StatusCode::ACCEPTED,
    )
    .await;
    call(
        app,
        Some(admin),
        "POST",
        &format!("{parameter_builds}/2/rerun"),
        Some(value!({"mode":"from_scratch"})),
        StatusCode::ACCEPTED,
    )
    .await;
    drive_via_rerun(app, admin, &parameter_builds, 3).await;
    let rerun = call(
        app,
        Some(admin),
        "GET",
        &format!("{parameter_builds}/3"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(rerun["stages"][0]["jobs"][0]["status"], "queued");
}

fn cancelled_count(metrics: &str) -> u64 {
    metrics
        .lines()
        .find_map(|line| {
            line.strip_prefix("sisyphus_builds_terminal_total{result=\"cancelled\"} ")
                .map(|value| value.parse().expect("cancelled counter"))
        })
        .unwrap_or(0)
}

async fn drive_via_rerun(app: &ContractApp, admin: &str, builds: &str, number: i64) {
    call(
        app,
        Some(admin),
        "POST",
        &format!("{builds}/{number}/cancel"),
        None,
        StatusCode::ACCEPTED,
    )
    .await;
    call(
        app,
        Some(admin),
        "POST",
        &format!("{builds}/{number}/rerun"),
        Some(value!({"mode":"from_failed"})),
        StatusCode::ACCEPTED,
    )
    .await;
}
