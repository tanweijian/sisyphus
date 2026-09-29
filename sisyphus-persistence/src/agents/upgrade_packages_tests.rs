use super::*;
use sha2::{Digest, Sha256};
use sisyphus_storage::artifacts::ByteStream;
use std::path::Path;

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream::{self, StreamExt};

    /// 临时库装配：bootstrap（迁移含 0014 upgrade_packages 表）+ 包存储。
    async fn fixture() -> (
        tempfile::TempDir,
        LocalDiskUpgradePackageStore,
        UpgradePackageRepo,
    ) {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
        let dir = tempfile::tempdir_in(root).expect("临时数据目录");
        let pool = crate::SqlitePersistence::open(dir.path())
            .await
            .expect("open")
            .into_legacy_bundle()
            .sqlite_pool_compat()
            .clone();
        let store = LocalDiskUpgradePackageStore::new(dir.path().join("upgrade-packages"));
        let repo = UpgradePackageRepo::new(pool);
        (dir, store, repo)
    }

    /// 字节流夹具。
    fn bytes_stream(data: &[u8]) -> ByteStream {
        let first = data[..data.len() / 2].to_vec();
        let second = data[data.len() / 2..].to_vec();
        stream::iter(vec![Ok(first), Ok(second)]).boxed()
    }

    /// sha256 hex（与存储侧同算法）。
    fn sha256_hex(data: &[u8]) -> String {
        format!("{:x}", Sha256::digest(data))
    }

    fn sample_meta(name: &str, bytes: &UpgradePackageBytes, created_at: i64) -> UpgradePackageMeta {
        UpgradePackageMeta {
            package_name: name.into(),
            version: AgentVersion {
                major: 0,
                minor: 1,
                patch: 0,
            },
            target_os: TargetOs::Linux,
            target_arch: TargetArch::X86_64,
            size: bytes.size,
            sha256: bytes.sha256.clone(),
            created_at,
        }
    }

    #[tokio::test]
    async fn store_streams_to_disk_with_sha256() {
        let (dir, store, repo) = fixture().await;
        let name = "sisyphus-agent-0.1.0-linux-x86_64.tar.gz";
        let data = b"upgrade package bytes".repeat(50);
        let bytes = store.store(name, bytes_stream(&data)).await.expect("落盘");
        assert_eq!(bytes.size, data.len() as u64);
        assert_eq!(bytes.sha256, sha256_hex(&data));

        // 磁盘布局：upgrade-packages/<name>，无 .part 残留。
        let file = dir.path().join("upgrade-packages").join(name);
        assert_eq!(tokio::fs::read(&file).await.expect("读回"), data);
        let entries = list_dir(&dir.path().join("upgrade-packages")).await;
        assert_eq!(entries, vec![name.to_string()], "无临时文件残留");

        // 元数据 round-trip（version JSON 落库可读回）。
        let meta = sample_meta(name, &bytes, 1_000);
        repo.record(&meta).await.expect("record");
        let found = repo.find(name).await.expect("find");
        assert_eq!(found, Some(meta));
    }

    #[tokio::test]
    async fn open_roundtrips_streaming_bytes() {
        let (dir, store, _repo) = fixture().await;
        let name = "sisyphus-agent-0.1.0-linux-aarch64.tar.gz";
        let data = vec![9u8; 200_000]; // > 64 KiB，跨块。
        store.store(name, bytes_stream(&data)).await.expect("落盘");
        let mut out = Vec::new();
        let mut stream = store.open(name).await.expect("open");
        while let Some(chunk) = stream.next().await {
            out.extend_from_slice(&chunk.expect("块"));
        }
        assert_eq!(out, data);
        assert!(dir.path().join("upgrade-packages").join(name).exists());
    }

    #[tokio::test]
    async fn reupload_same_name_overwrites_atomically() {
        let (_dir, store, repo) = fixture().await;
        let name = "sisyphus-agent-0.1.0-windows-x86_64.zip";
        let b1 = store
            .store(name, bytes_stream(b"v1-bytes"))
            .await
            .expect("首传");
        repo.record(&sample_meta(name, &b1, 1_000))
            .await
            .expect("record v1");
        let b2 = store
            .store(name, bytes_stream(b"v2-longer-bytes"))
            .await
            .expect("再传");
        repo.record(&sample_meta(name, &b2, 2_000))
            .await
            .expect("record v2");
        let found = repo.find(name).await.expect("find");
        assert_eq!(
            found.as_ref().map(|m| m.sha256.clone()),
            Some(sha256_hex(b"v2-longer-bytes")),
            "覆盖为最新"
        );
        assert_eq!(repo.list().await.unwrap().len(), 1, "唯一——覆盖非新增");
    }

    #[tokio::test]
    async fn list_orders_by_name_and_delete_removes_both_layers() {
        let (_dir, store, repo) = fixture().await;
        for name in [
            "sisyphus-agent-0.1.0-linux-x86_64.tar.gz",
            "sisyphus-agent-0.1.0-macos-aarch64.tar.gz",
            "sisyphus-agent-0.0.0-linux-x86_64.tar.gz",
        ] {
            let bytes = store.store(name, bytes_stream(b"pkg")).await.expect("落盘");
            repo.record(&sample_meta(name, &bytes, 1_000))
                .await
                .expect("record");
        }
        let names: Vec<String> = repo
            .list()
            .await
            .unwrap()
            .into_iter()
            .map(|m| m.package_name)
            .collect();
        assert_eq!(
            names,
            vec![
                "sisyphus-agent-0.0.0-linux-x86_64.tar.gz".to_string(),
                "sisyphus-agent-0.1.0-linux-x86_64.tar.gz".to_string(),
                "sisyphus-agent-0.1.0-macos-aarch64.tar.gz".to_string(),
            ],
            "按包名排序"
        );

        // 删一个：元数据行 + 字节文件皆无。
        let gone = "sisyphus-agent-0.0.0-linux-x86_64.tar.gz";
        assert!(repo.delete(gone).await.unwrap(), "删除应命中");
        store.delete(gone).await.expect("字节删");
        assert!(repo.find(gone).await.unwrap().is_none());
        assert_eq!(repo.list().await.unwrap().len(), 2);
        // 再删同一个：false（幂等）。
        assert!(!repo.delete(gone).await.unwrap(), "已删再删 false");
    }

    #[tokio::test]
    async fn open_missing_package_is_not_found() {
        let (_dir, store, repo) = fixture().await;
        #[allow(clippy::err_expect)] // ByteStream 未实现 Debug
        let err = store
            .open("sisyphus-agent-0.1.0-linux-x86_64.tar.gz")
            .await
            .err()
            .expect("缺失包应 NotFound");
        assert!(matches!(err, StoreError::NotFound(_)), "{err}");
        assert!(
            repo.find("sisyphus-agent-0.1.0-linux-x86_64.tar.gz")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn names_with_path_segments_are_rejected() {
        let (_dir, store, _repo) = fixture().await;
        for bad in ["", " ", "..", ".", "a/b", "a\\b", "na\u{0}me"] {
            let err = store
                .store(bad, bytes_stream(b"x"))
                .await
                .expect_err("{bad:?} 应拒绝");
            assert!(matches!(err, StoreError::Invalid(_)), "{bad:?}: {err}");
        }
    }

    /// 枚举目录内文件名（tokio ReadDir 逐 next_entry）。
    async fn list_dir(dir: &Path) -> Vec<String> {
        let mut rd = tokio::fs::read_dir(dir).await.expect("枚举");
        let mut out = Vec::new();
        while let Some(entry) = rd.next_entry().await.expect("逐项") {
            out.push(entry.file_name().to_string_lossy().into_owned());
        }
        out
    }
}
