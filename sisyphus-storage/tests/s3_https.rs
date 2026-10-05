//! Storage 独立进程验证 S3 自定义 CA 与证书/主机名拒绝路径。

#[path = "../../tests/support/tls.rs"]
mod tls;

#[path = "../../tests/support/tempdir.rs"]
mod test_tempdir;

use axum::Router;
use axum::routing::head;
use sisyphus_storage::S3Config;
use sisyphus_storage::object_store::s3::S3Client;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s3_https_preserves_custom_ca_and_rejects_untrusted_or_wrong_names() {
    assert!(rustls::crypto::CryptoProvider::get_default().is_none());
    let dir = test_tempdir::tempdir().unwrap();
    let ca_path = dir.path().join("ca.pem");
    std::fs::write(&ca_path, tls::CA).unwrap();
    let server = tls::HttpsServer::spawn(
        Router::new().route("/bucket", head(|| async { axum::http::StatusCode::OK })),
    )
    .await;
    let mut cfg = S3Config {
        endpoint: server.url(),
        region: "test".into(),
        bucket: "bucket".into(),
        prefix: String::new(),
        access_key_id: "test".into(),
        secret_access_key: "test".into(),
        path_style: true,
        ca_path: Some(ca_path.clone()),
    };
    S3Client::new(&cfg).unwrap().head_bucket().await.unwrap();
    cfg.ca_path = None;
    assert!(S3Client::new(&cfg).unwrap().head_bucket().await.is_err());
    cfg.ca_path = Some(std::path::PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../tests/fixtures/tls/wrong-ca.pem"
    )));
    assert!(S3Client::new(&cfg).unwrap().head_bucket().await.is_err());
    cfg.ca_path = Some(ca_path);
    cfg.endpoint = format!("https://127.0.0.1:{}", server.addr.port());
    assert!(S3Client::new(&cfg).unwrap().head_bucket().await.is_err());
}
