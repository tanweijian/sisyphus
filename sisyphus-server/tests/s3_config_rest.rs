//! 票 #122：未配置 S3 时制品库入口不可用、凭据不进 API、本地产物不受影响。

mod common;

use common::{body_json, req_with_cookie, setup_and_login, test_app};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn artifact_repository_is_unavailable_without_s3() {
    let app = test_app().await;
    let cookie = setup_and_login(&app).await;
    let resp = req_with_cookie(
        &app,
        "GET",
        "/api/v1/artifact-repository",
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let body = body_json(resp).await;
    assert_eq!(body["available"], false);
    assert_eq!(body["reason"], "s3_unconfigured");
    assert!(body.get("backend").is_none() || body["backend"].is_null());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s3_config_get_is_redacted_and_unconfigured() {
    let app = test_app().await;
    let cookie = setup_and_login(&app).await;
    let resp = req_with_cookie(&app, "GET", "/api/v1/config/s3", None, Some(&cookie)).await;
    assert_eq!(resp.status(), 200);
    let body = body_json(resp).await;
    assert_eq!(body["configured"], false);
    let dump = body.to_string();
    assert!(!dump.contains("secret"), "{dump}");
    assert!(!dump.contains("access_key"), "{dump}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s3_test_connection_without_config_is_conflict() {
    let app = test_app().await;
    let cookie = setup_and_login(&app).await;
    let resp = req_with_cookie(
        &app,
        "POST",
        "/api/v1/config/s3/test-connection",
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(resp.status(), 409);
    let body = body_json(resp).await;
    let msg = body["message"].as_str().unwrap_or_default();
    assert!(msg.contains("未配置"), "{msg}");
    assert!(!msg.contains("secret"), "{msg}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unauthenticated_repository_status_is_401() {
    let app = test_app().await;
    let resp = common::get(&app, "/api/v1/artifact-repository").await;
    assert_eq!(resp.status(), 401);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn storage_consistency_is_read_only_and_reports_backlog() {
    let app = test_app().await;
    let cookie = setup_and_login(&app).await;
    let resp = req_with_cookie(
        &app,
        "GET",
        "/api/v1/storage/consistency",
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let body = body_json(resp).await;
    assert_eq!(body["deep_hash"], false);
    assert!(body["findings"].is_array());
    assert!(body["backlog"]["pending_uploads"].is_number());
    assert!(body["errors"].is_array());
}
