//! The same artifact publication, archive and SSE contract on both databases.
use super::*;
use serde_json::json as value;
use sha2::{Digest, Sha256};

pub(super) async fn run(app: &ContractApp, admin: &str, outsider: &str, agent: &str) {
    let project = request(app, "POST", "/api/v1/projects", Some(r#"{"name":"transfer-project","scm_type":"git","scm_url":"https://example.com/transfer.git","default_branch":"main"}"#), Some(admin)).await;
    assert_eq!(project.status(), StatusCode::CREATED);
    let pipeline = "/api/v1/projects/transfer-project/pipelines/transfer-contract";
    let definition = value!({"name":"transfer-contract", "stages":[{"name":"main", "jobs":[{
        "name":"compile", "steps":[{"type":"shell","config":{"command":"echo contract"}}],
        "artifact_uploads":[{"name":"result","path":"result"},{"name":"bundle","path":"bundle"}]
    }]}]});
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
    let build = format!("{builds}/1");
    assert_eq!(
        request(app, "POST", &format!("{build}/cancel"), None, Some(admin))
            .await
            .status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        request(
            app,
            "POST",
            &format!("{build}/rerun"),
            Some(r#"{"mode":"from_failed"}"#),
            Some(admin)
        )
        .await
        .status(),
        StatusCode::ACCEPTED
    );
    // A scheduler assignment and terminal report have no HTTP write API. Arrange
    // that historical data, then observe every transfer result through Router.
    app.seed_execution_history("UPDATE jobs SET agent_id = (SELECT id FROM agents WHERE name = 'contract-agent'), status = 'succeeded', finished_at = 1000 WHERE build_id IN (SELECT id FROM builds WHERE pipeline_name = 'transfer-contract')").await;
    app.seed_execution_history("UPDATE builds SET status = 'succeeded', finished_at = 1000 WHERE pipeline_name = 'transfer-contract'").await;
    let detail = json(request(app, "GET", &build, None, Some(admin)).await).await;
    let job = detail["stages"][0]["jobs"][0]["id"].as_i64().unwrap();
    let attempt = detail["stages"][0]["jobs"][0]["attempt"].as_i64().unwrap();
    let agent_request = |method, path: &str, body: &'static str| {
        Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {agent}"))
            .body(Body::from(body))
            .unwrap()
    };
    let user_denied = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/me")
                .header(header::AUTHORIZATION, format!("Bearer {agent}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(user_denied.status(), StatusCode::UNAUTHORIZED);
    let upload = format!("/api/v1/agent/artifacts/{job}/result");
    let content = "router artifact";
    let sha = format!("{:x}", Sha256::digest(content));
    let uploaded = app
        .router
        .clone()
        .oneshot(agent_request("POST", &upload, content))
        .await
        .unwrap();
    assert_eq!(uploaded.status(), StatusCode::CREATED);
    let uploaded = json(uploaded).await;
    assert_eq!(uploaded["sha256"], sha);
    assert_eq!(uploaded["size"], content.len());
    let hidden = app
        .router
        .clone()
        .oneshot(agent_request(
            "POST",
            "/api/v1/agent/artifacts/9223372036854775807/result",
            content,
        ))
        .await
        .unwrap();
    assert_eq!(hidden.status(), StatusCode::NOT_FOUND);
    let download = format!("{build}/artifacts/result");
    assert_eq!(
        request(app, "GET", &download, None, Some(outsider))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    let downloaded = request(app, "GET", &download, None, Some(admin)).await;
    assert_eq!(downloaded.status(), StatusCode::OK);
    assert_eq!(
        downloaded.into_body().collect().await.unwrap().to_bytes(),
        content
    );

    // A real object can disappear independently of either database. Arrange the
    // filesystem failure, then observe diagnosis, durable state and retry via HTTP.
    let data_dir = app
        ._sqlite
        .as_ref()
        .map(|app| app.state.data_dir.clone())
        .unwrap_or_else(|| app._postgres_dir.as_ref().unwrap().path().to_path_buf());
    let lost = fs::read_dir(data_dir.join("artifacts"))
        .unwrap()
        .map(|entry| entry.unwrap().path().join("result"))
        .find(|path| path.is_file())
        .expect("fixture artifact body");
    fs::remove_file(&lost).expect("simulate lost artifact body");
    let report = request(app, "GET", "/api/v1/storage/consistency", None, Some(admin)).await;
    assert_eq!(report.status(), StatusCode::OK);
    let report = json(report).await;
    assert!(
        report["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| finding["resource"] == "artifact"
                && finding["kind"] == "ready_missing_object")
    );
    assert_eq!(
        request(app, "GET", &download, None, Some(admin))
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let listing =
        json(request(app, "GET", &format!("{build}/artifacts"), None, Some(admin)).await).await;
    assert_eq!(listing["items"][0]["state"], "missing");
    assert_eq!(
        app.router
            .clone()
            .oneshot(agent_request("POST", &upload, content))
            .await
            .unwrap()
            .status(),
        StatusCode::CREATED
    );
    let recovered = request(app, "GET", &download, None, Some(admin)).await;
    assert_eq!(recovered.status(), StatusCode::OK);
    assert_eq!(
        recovered.into_body().collect().await.unwrap().to_bytes(),
        content
    );

    let sets = format!("/api/v1/agent/artifacts/{job}/sets");
    let invalid = agent_json(app, agent, &sets, value!({"name":"bundle","entries":[
        {"path":"../outside","kind":"file","size":3,"sha256":format!("{:x}", Sha256::digest(b"abc")),"executable":false}
    ]})).await;
    assert_eq!(invalid.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        json(invalid).await["detail"]["errors"][0]["path"],
        "entries.path"
    );
    let manifest = value!({"name":"bundle","entries":[
        {"path":"file.txt","kind":"file","size":3,"sha256":format!("{:x}", Sha256::digest(b"abc")),"executable":false}
    ]});
    let created = agent_json(app, agent, &sets, manifest.clone()).await;
    assert_eq!(created.status(), StatusCode::OK);
    let created = json(created).await;
    let set_id = created["set"]["id"].as_i64().unwrap();
    let publish = format!("{sets}/{set_id}/publish");
    assert_eq!(
        agent_json(app, agent, &publish, value!({})).await.status(),
        StatusCode::CONFLICT
    );
    let visible_sets = format!("{build}/artifact-sets");
    assert!(
        json(request(app, "GET", &visible_sets, None, Some(admin)).await).await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let private_name = created["entries"][0]["artifact_name"].as_str().unwrap();
    let file_upload = format!("/api/v1/agent/artifacts/{job}/{private_name}");
    assert_eq!(
        app.router
            .clone()
            .oneshot(agent_request("POST", &file_upload, "abc"))
            .await
            .unwrap()
            .status(),
        StatusCode::CREATED
    );
    let (first, second) = tokio::join!(
        agent_json(app, agent, &publish, value!({})),
        agent_json(app, agent, &publish, value!({}))
    );
    let mut statuses = [first.status().as_u16(), second.status().as_u16()];
    statuses.sort();
    assert_eq!(
        statuses,
        [200, 201],
        "one publication and one idempotent retry"
    );
    let listed = json(request(app, "GET", &visible_sets, None, Some(admin)).await).await;
    assert_eq!(listed["items"][0]["availability"], "ready");
    let file_download = format!("{visible_sets}/{set_id}/file?path=file.txt");
    let downloaded = request(app, "GET", &file_download, None, Some(admin)).await;
    assert_eq!(downloaded.status(), StatusCode::OK);
    assert_eq!(
        downloaded.into_body().collect().await.unwrap().to_bytes(),
        "abc"
    );

    let sha = format!("{:x}", Sha256::digest(b"SYLOGA01"));
    let index = value!({"execution_finished_at_ms":1000,"job_id":job.to_string(),"attempt":attempt,
        "first_seq":null,"last_seq":null,"raw_bytes":0,"compressed_bytes":8,"sha256":sha,"frames":[]});
    let logs = format!("{build}/jobs/compile/attempts/{attempt}/logs");
    let archive_base = format!("/api/v1/agent/log-archives/{job}/{attempt}");
    let pending = agent_json(
        app,
        agent,
        &format!("{archive_base}/upload-url"),
        value!({"index":index}),
    )
    .await;
    assert_eq!(pending.status(), StatusCode::OK);
    assert_eq!(json(pending).await["state"], "pending");
    assert_eq!(
        json(request(app, "GET", &format!("{logs}/status"), None, Some(admin)).await).await["state"],
        "pending"
    );
    let mut incomplete = agent_request(
        "POST",
        &format!("{archive_base}?size=8&sha256={sha}"),
        "SYLOG",
    );
    incomplete.headers_mut().insert(
        "x-sisyphus-archive-index",
        index.to_string().parse().unwrap(),
    );
    let incomplete = app.router.clone().oneshot(incomplete).await.unwrap();
    assert_eq!(incomplete.status(), StatusCode::CONFLICT);
    assert_eq!(
        json(request(app, "GET", &format!("{logs}/status"), None, Some(admin)).await).await["state"],
        "pending"
    );
    let mut archive = agent_request(
        "POST",
        &format!("/api/v1/agent/log-archives/{job}/{attempt}?size=8&sha256={sha}"),
        "SYLOGA01",
    );
    archive.headers_mut().insert(
        "x-sisyphus-archive-index",
        index.to_string().parse().unwrap(),
    );
    let published = app.router.clone().oneshot(archive).await.unwrap();
    assert_eq!(published.status(), StatusCode::OK);
    assert_eq!(json(published).await["state"], "ready");
    assert_eq!(
        json(request(app, "GET", &format!("{logs}/status"), None, Some(admin)).await).await["state"],
        "ready"
    );
    let stream = request(app, "GET", &format!("{logs}/stream"), None, Some(admin)).await;
    assert_eq!(stream.status(), StatusCode::OK);
    assert_eq!(stream.headers()[header::CONTENT_TYPE], "text/event-stream");
    let body = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        stream.into_body().collect(),
    )
    .await
    .expect("terminal SSE closes")
    .unwrap()
    .to_bytes();
    assert!(String::from_utf8_lossy(&body).contains("event: job_end"));
    let removed = request(app, "DELETE", &build, None, Some(admin)).await;
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        request(app, "GET", &download, None, Some(admin))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(app, "GET", &build, None, Some(admin))
            .await
            .status(),
        StatusCode::OK,
        "cleanup preserves execution history"
    );
    assert_eq!(
        request(
            app,
            "DELETE",
            "/api/v1/projects/transfer-project",
            None,
            Some(admin)
        )
        .await
        .status(),
        StatusCode::ACCEPTED
    );
    for suffix in ["", "/upload-url", "/complete"] {
        let body = value!({"index":index}).to_string();
        let blocked = app
            .router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/api/v1/agent/log-archives/{job}/{attempt}{suffix}?size=8&sha256={sha}"
                    ))
                    .header(header::AUTHORIZATION, format!("Bearer {agent}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            blocked.status(),
            StatusCode::NOT_FOUND,
            "deleting project {suffix}"
        );
    }
}

async fn agent_json(
    app: &ContractApp,
    agent: &str,
    path: &str,
    body: serde_json::Value,
) -> Response {
    app.router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {agent}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}
