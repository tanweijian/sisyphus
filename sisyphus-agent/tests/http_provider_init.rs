//! 独立进程验证 HTTP 构造入口不依赖 main、SMTP 或其它测试先安装 provider。

#[test]
fn independent_and_concurrent_http_construction() {
    assert!(rustls::crypto::CryptoProvider::get_default().is_none());
    let threads: Vec<_> = (0..8)
        .map(|_| std::thread::spawn(|| sisyphus_agent::http_client_builder().build().unwrap()))
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    sisyphus_agent::upgrader::ReqwestDownloader::new();
    sisyphus_agent::artifacts::RealArtifactIo::new(None, None);
    assert!(rustls::crypto::CryptoProvider::get_default().is_some());
}
