//! 真实 ring HTTPS 握手与注册、升级、产物传输，以及证书/主机名拒绝路径。

#[path = "../../tests/support/tls.rs"]
mod tls;

use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use sisyphus_agent::artifacts::{ArtifactIo, RealArtifactIo};
use sisyphus_agent::upgrader::{Downloader, ReqwestDownloader};

fn trusted_builder() -> reqwest::ClientBuilder {
    sisyphus_agent::http_client_builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .add_root_certificate(reqwest::Certificate::from_pem(tls::CA).unwrap())
        .redirect(reqwest::redirect::Policy::none())
}

fn assert_token(headers: &HeaderMap) {
    assert_eq!(headers["authorization"], "Bearer sisa_https_test");
}

#[tokio::test]
async fn https_registration_upgrade_and_artifacts_validate_certificates() {
    let app = Router::new()
        .route(
            "/api/v1/agent/register",
            post(
                |axum::Json(body): axum::Json<serde_json::Value>| async move {
                    assert_eq!(body["register_code"], "code");
                    axum::Json(serde_json::json!({"token": "sisa_https_test"}))
                },
            ),
        )
        .route(
            "/upgrade",
            get(|headers: HeaderMap| async move {
                assert_token(&headers);
                b"upgrade-bytes".as_slice()
            }),
        )
        .route(
            "/api/v1/agent/artifacts/job/bundle/upload-url",
            post(|| async { StatusCode::CONFLICT }),
        )
        .route(
            "/api/v1/agent/artifacts/job/bundle",
            post(|headers: HeaderMap, body: axum::body::Bytes| async move {
                assert_token(&headers);
                assert_eq!(body.as_ref(), b"artifact-bytes");
                StatusCode::CREATED
            }),
        )
        .route(
            "/api/v1/agent/artifacts/job/downloads/source/bundle",
            get(|headers: HeaderMap| async move {
                assert_token(&headers);
                b"artifact-bytes".as_slice()
            }),
        );
    let server = tls::HttpsServer::spawn(app).await;
    let base = server.url();
    let client = trusted_builder().build().unwrap();
    let token = sisyphus_agent::register::register(&client, &base, "agent", "code")
        .await
        .unwrap();
    assert_eq!(token, "sisa_https_test");
    let downloader = ReqwestDownloader::with_client(client.clone());
    assert_eq!(
        downloader
            .download(&format!("{base}/upgrade"), Some(&token))
            .await
            .unwrap(),
        b"upgrade-bytes"
    );
    let artifacts = RealArtifactIo::with_client(client, Some(base.clone()), Some(token));
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    std::fs::write(&source, b"artifact-bytes").unwrap();
    artifacts.upload("job", "bundle", &source).await.unwrap();
    let dest = dir.path().join("download");
    artifacts
        .download("job", "source", "bundle", &dest)
        .await
        .unwrap();
    assert_eq!(std::fs::read(dest).unwrap(), b"artifact-bytes");

    let untrusted = sisyphus_agent::http_client_builder()
        .no_proxy()
        .build()
        .unwrap();
    let error = sisyphus_agent::register::register(&untrusted, &base, "agent", "code")
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        sisyphus_agent::register::RegisterError::Network(_)
    ));
    let bad_host = base.replace("localhost", "127.0.0.1");
    assert!(
        ReqwestDownloader::with_client(trusted_builder().build().unwrap())
            .download(&format!("{bad_host}/upgrade"), Some("sisa_https_test"))
            .await
            .is_err()
    );
    let rejected =
        RealArtifactIo::with_client(untrusted, Some(base), Some("sisa_https_test".into()));
    assert!(matches!(
        rejected.upload("job", "bundle", &source).await,
        Err(sisyphus_agent::artifacts::ArtifactError::Network(_))
    ));
}
