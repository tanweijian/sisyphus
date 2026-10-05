//! Filesystem object adapter. The root is supplied by the caller; keys stay relative to it.

use futures::StreamExt;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use super::{
    ObjectError, ObjectInfo, ObjectStore, ObjectStream, WrittenObject, validate_object_key,
};

const IO_CHUNK: usize = 64 * 1024;
const STAGING_DIR: &str = ".sisyphus-object-staging";
const STAGING_MAX_AGE_MS: u128 = 7 * 24 * 60 * 60 * 1000;

/// Local filesystem object store rooted at a caller-owned directory.
#[derive(Debug, Clone)]
pub struct LocalObjectStore {
    root: PathBuf,
}

impl LocalObjectStore {
    /// Construct an adapter without creating the root directory.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
    /// Return the configured root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Verify caller-supplied content measurements before atomically publishing a file.
    pub async fn put_checked(
        &self,
        key: &str,
        mut body: ObjectStream,
        expected: Option<(u64, &str)>,
    ) -> Result<WrittenObject, ObjectError> {
        self.validate_local_key(key)?;
        self.prepare_parent(key).await?;
        let path = self.root.join(key);
        let staging = self.prepare_staging_dir().await?;
        cleanup_stale_staging(&staging).await?;
        let tmp = staging.join(part_suffix());
        let result = async {
            let mut file = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .await
                .map_err(ObjectError::Io)?;
            let mut hasher = Sha256::new();
            let mut size = 0_u64;
            while let Some(chunk) = body.next().await {
                let chunk = chunk.map_err(ObjectError::Io)?;
                file.write_all(&chunk).await.map_err(ObjectError::Io)?;
                hasher.update(&chunk);
                size += chunk.len() as u64;
            }
            file.flush().await.map_err(ObjectError::Io)?;
            drop(file);
            let written = WrittenObject {
                size,
                sha256: format!("{:x}", hasher.finalize()),
            };
            if expected.is_some_and(|(size, sha)| written.size != size || written.sha256 != sha) {
                return Err(ObjectError::Backend("对象大小或摘要与预期不符".into()));
            }
            self.reject_symlink_components(key).await?;
            tokio::fs::rename(&tmp, &path)
                .await
                .map_err(ObjectError::Io)?;
            Ok(written)
        }
        .await;
        if result.is_err() {
            let _ = tokio::fs::remove_file(&tmp).await;
        }
        result
    }

    fn validate_local_key(&self, key: &str) -> Result<(), ObjectError> {
        validate_object_key(key)?;
        if cfg!(windows) && key.contains(':') {
            return Err(ObjectError::InvalidKey(format!("本地对象 key 非法：{key}")));
        }
        if key.split('/').next() == Some(STAGING_DIR) {
            return Err(ObjectError::InvalidKey(format!(
                "对象 key 使用内部暂存目录：{key}"
            )));
        }
        Ok(())
    }

    async fn prepare_staging_dir(&self) -> Result<PathBuf, ObjectError> {
        let dir = self.root.join(STAGING_DIR);
        match tokio::fs::create_dir(&dir).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(ObjectError::Io(e)),
        }
        let meta = tokio::fs::symlink_metadata(&dir)
            .await
            .map_err(ObjectError::Io)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(ObjectError::InvalidKey("对象暂存目录不可用".into()));
        }
        Ok(dir)
    }

    async fn prepare_parent(&self, key: &str) -> Result<(), ObjectError> {
        tokio::fs::create_dir_all(&self.root)
            .await
            .map_err(ObjectError::Io)?;
        let mut dir = self.root.clone();
        let Some((parent_key, _)) = key.rsplit_once('/') else {
            return self.reject_symlink_components(key).await;
        };
        for segment in parent_key.split('/') {
            dir.push(segment);
            match tokio::fs::symlink_metadata(&dir).await {
                Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                    return Err(ObjectError::InvalidKey(format!(
                        "对象路径包含非目录或符号链接：{key}"
                    )));
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    match tokio::fs::create_dir(&dir).await {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                        Err(e) => return Err(ObjectError::Io(e)),
                    }
                    let meta = tokio::fs::symlink_metadata(&dir)
                        .await
                        .map_err(ObjectError::Io)?;
                    if meta.file_type().is_symlink() || !meta.is_dir() {
                        return Err(ObjectError::InvalidKey(format!(
                            "对象路径包含非目录或符号链接：{key}"
                        )));
                    }
                }
                Err(e) => return Err(ObjectError::Io(e)),
            }
        }
        self.reject_symlink_components(key).await
    }

    async fn reject_symlink_components(&self, key: &str) -> Result<(), ObjectError> {
        let mut path = self.root.clone();
        for segment in key.split('/') {
            path.push(segment);
            match tokio::fs::symlink_metadata(&path).await {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(ObjectError::InvalidKey(format!(
                        "对象路径包含符号链接：{key}"
                    )));
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                Err(e) => return Err(ObjectError::Io(e)),
            }
        }
        Ok(())
    }
}

impl ObjectStore for LocalObjectStore {
    async fn get_range(&self, key: &str, start: u64, end: u64) -> Result<Vec<u8>, ObjectError> {
        let len = end
            .checked_sub(start)
            .and_then(|n| n.checked_add(1))
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| ObjectError::InvalidKey("对象字节范围非法".into()))?;
        self.validate_local_key(key)?;
        self.reject_symlink_components(key).await?;
        let mut file = tokio::fs::File::open(self.root.join(key))
            .await
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    ObjectError::NotFound(format!("对象 {key} 不存在"))
                } else {
                    ObjectError::Io(error)
                }
            })?;
        file.seek(std::io::SeekFrom::Start(start))
            .await
            .map_err(ObjectError::Io)?;
        let mut bytes = vec![0; len];
        file.read_exact(&mut bytes).await.map_err(ObjectError::Io)?;
        Ok(bytes)
    }

    async fn put(&self, key: &str, body: ObjectStream) -> Result<WrittenObject, ObjectError> {
        self.put_checked(key, body, None).await
    }

    async fn get(&self, key: &str) -> Result<ObjectStream, ObjectError> {
        self.validate_local_key(key)?;
        self.reject_symlink_components(key).await?;
        let file = tokio::fs::File::open(self.root.join(key))
            .await
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => ObjectError::NotFound(format!("对象 {key} 不存在")),
                std::io::ErrorKind::PermissionDenied => {
                    ObjectError::Access(format!("对象 {key} 不可读取"))
                }
                _ => ObjectError::Io(e),
            })?;
        Ok(futures::stream::unfold(file, |mut file| async move {
            let mut buf = vec![0; IO_CHUNK];
            match file.read(&mut buf).await {
                Ok(0) => None,
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok(buf), file))
                }
                Err(e) => Some((Err(e), file)),
            }
        })
        .boxed())
    }

    async fn head(&self, key: &str) -> Result<ObjectInfo, ObjectError> {
        self.validate_local_key(key)?;
        self.reject_symlink_components(key).await?;
        match tokio::fs::metadata(self.root.join(key)).await {
            Ok(meta) if meta.is_file() => Ok(ObjectInfo {
                key: key.into(),
                size: meta.len(),
            }),
            Ok(_) => Err(ObjectError::NotFound(format!("对象 {key} 不存在"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(ObjectError::NotFound(format!("对象 {key} 不存在")))
            }
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                Err(ObjectError::Access(format!("对象 {key} 不可读取")))
            }
            Err(e) => Err(ObjectError::Io(e)),
        }
    }

    async fn list(&self, prefix: &str) -> Result<Vec<ObjectInfo>, ObjectError> {
        if !prefix.is_empty() {
            validate_object_key(prefix.trim_end_matches('/'))?;
        }
        let mut pending = vec![self.root.clone()];
        let mut objects = Vec::new();
        while let Some(dir) = pending.pop() {
            let mut entries = match tokio::fs::read_dir(&dir).await {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && dir == self.root => {
                    return Ok(objects);
                }
                Err(e) => return Err(ObjectError::Io(e)),
            };
            while let Some(entry) = entries.next_entry().await.map_err(ObjectError::Io)? {
                let kind = entry.file_type().await.map_err(ObjectError::Io)?;
                if kind.is_symlink() {
                    continue;
                }
                if dir == self.root && entry.file_name() == STAGING_DIR {
                    continue;
                }
                if kind.is_dir() {
                    pending.push(entry.path());
                    continue;
                }
                if !kind.is_file() {
                    continue;
                }
                let key = entry
                    .path()
                    .strip_prefix(&self.root)
                    .expect("entry beneath root")
                    .to_string_lossy()
                    .replace('\\', "/");
                if key.starts_with(prefix) {
                    let size = entry.metadata().await.map_err(ObjectError::Io)?.len();
                    objects.push(ObjectInfo { key, size });
                }
            }
        }
        objects.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(objects)
    }

    async fn delete(&self, key: &str) -> Result<(), ObjectError> {
        self.validate_local_key(key)?;
        self.reject_symlink_components(key).await?;
        match tokio::fs::remove_file(self.root.join(key)).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                Err(ObjectError::Access(format!("对象 {key} 不可删除")))
            }
            Err(e) => Err(ObjectError::Io(e)),
        }
    }
}

fn part_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("{millis}-{seq}")
}

async fn cleanup_stale_staging(dir: &Path) -> Result<(), ObjectError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let cutoff = now.saturating_sub(STAGING_MAX_AGE_MS);
    let mut entries = tokio::fs::read_dir(dir).await.map_err(ObjectError::Io)?;
    while let Some(entry) = entries.next_entry().await.map_err(ObjectError::Io)? {
        if !entry.file_type().await.map_err(ObjectError::Io)?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some((millis, seq)) = name.split_once('-') else {
            continue;
        };
        if !seq.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        if millis.parse::<u128>().is_ok_and(|millis| millis < cutoff) {
            // An older writer may still hold this file open; let a later write retry.
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn object_lifecycle_streams_and_preserves_relative_keys() {
        let dir = crate::test_tempdir::tempdir_in(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target"),
        )
        .unwrap();
        let store = LocalObjectStore::new(dir.path().join("objects"));
        let body =
            futures::stream::iter(vec![Ok(b"hello ".to_vec()), Ok(b"world".to_vec())]).boxed();
        let written = store.put("artifacts/42/file", body).await.unwrap();
        assert_eq!(written.size, 11);
        assert_eq!(
            written.sha256,
            "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
        );
        assert_eq!(store.head("artifacts/42/file").await.unwrap().size, 11);
        assert_eq!(
            store.list("artifacts/42/").await.unwrap(),
            vec![ObjectInfo {
                key: "artifacts/42/file".into(),
                size: 11
            }]
        );
        let bytes = store
            .get("artifacts/42/file")
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .concat();
        assert_eq!(bytes, b"hello world");
        assert_eq!(
            store.get_range("artifacts/42/file", 6, 10).await.unwrap(),
            b"world"
        );
        let hidden = futures::stream::once(async { Ok(b"visible".to_vec()) }).boxed();
        store.put("artifacts/42/.part-123-0", hidden).await.unwrap();
        assert!(
            store
                .list("artifacts/42/")
                .await
                .unwrap()
                .iter()
                .any(|info| info.key == "artifacts/42/.part-123-0")
        );
        store.delete("artifacts/42/file").await.unwrap();
        store.delete("artifacts/42/file").await.unwrap();
        assert!(matches!(
            store.head("artifacts/42/file").await,
            Err(ObjectError::NotFound(_))
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn invalid_keys_and_failed_verification_never_publish() {
        let dir = crate::test_tempdir::tempdir_in(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target"),
        )
        .unwrap();
        let store = LocalObjectStore::new(dir.path().to_path_buf());
        for key in [
            "../outside",
            "/absolute",
            "a/../b",
            "a\\b",
            ".sisyphus-object-staging/x",
        ] {
            assert!(matches!(
                store.put(key, futures::stream::empty().boxed()).await,
                Err(ObjectError::InvalidKey(_))
            ));
        }
        #[cfg(windows)]
        assert!(matches!(
            store
                .put("C:/drive", futures::stream::empty().boxed())
                .await,
            Err(ObjectError::InvalidKey(_))
        ));
        let body = futures::stream::once(async { Ok(b"bad".to_vec()) }).boxed();
        assert!(
            store
                .put_checked("build/file", body, Some((3, "wrong")))
                .await
                .is_err()
        );
        assert!(matches!(
            store.head("build/file").await,
            Err(ObjectError::NotFound(_))
        ));
        assert!(store.list("").await.unwrap().is_empty());
        let stale = store.root().join(STAGING_DIR).join("0-0");
        tokio::fs::write(&stale, b"orphan").await.unwrap();
        store
            .put("build/next", futures::stream::empty().boxed())
            .await
            .unwrap();
        assert!(!stale.exists(), "subsequent writes reclaim crashed uploads");
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn symlink_inside_root_cannot_escape_for_any_operation() {
        let dir = crate::test_tempdir::tempdir_in(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target"),
        )
        .unwrap();
        let root = dir.path().join("root");
        let outside = dir.path().join("outside");
        tokio::fs::create_dir_all(&root).await.unwrap();
        tokio::fs::create_dir_all(&outside).await.unwrap();
        std::os::unix::fs::symlink(&outside, root.join("escape")).unwrap();
        let store = LocalObjectStore::new(root);
        let key = "escape/file";
        assert!(matches!(
            store.put(key, futures::stream::empty().boxed()).await,
            Err(ObjectError::InvalidKey(_))
        ));
        assert!(matches!(
            store.get(key).await,
            Err(ObjectError::InvalidKey(_))
        ));
        assert!(matches!(
            store.head(key).await,
            Err(ObjectError::InvalidKey(_))
        ));
        assert!(matches!(
            store.delete(key).await,
            Err(ObjectError::InvalidKey(_))
        ));
        assert!(!outside.join("file").exists());
    }
}
