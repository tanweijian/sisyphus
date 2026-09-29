//! Local archive bytes are handled by the generic object adapter. Older
//! absolute paths outside the configured root remain readable until retention.

use std::{io, path::Path};

use futures::{StreamExt, stream};
use sisyphus_storage::{
    database::StoreError,
    object_store::{LocalObjectStore, ObjectStore},
};
use tokio::io::AsyncReadExt;

fn object_key<'a>(root: &Path, path: &'a Path) -> Option<&'a str> {
    path.strip_prefix(root)
        .ok()?
        .to_str()
        .filter(|key| !key.is_empty() && !key.contains(['/', '\\']) && *key != "." && *key != "..")
}

fn object_error(error: impl std::error::Error + Send + Sync + 'static) -> StoreError {
    StoreError::Io(io::Error::other(error))
}

pub(super) async fn publish(
    root: &Path,
    body_path: &Path,
    final_path: &Path,
    index_path: &Path,
    index_data: Vec<u8>,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<(), StoreError> {
    let body_key = object_key(root, final_path)
        .ok_or_else(|| StoreError::Invalid("日志归档对象路径非法".into()))?;
    let index_key = object_key(root, index_path)
        .ok_or_else(|| StoreError::Invalid("日志归档索引路径非法".into()))?;
    let file = tokio::fs::File::open(body_path).await?;
    let body = stream::try_unfold(file, |mut file| async move {
        let mut chunk = vec![0; 64 * 1024];
        let count = file.read(&mut chunk).await?;
        if count == 0 {
            Ok::<_, io::Error>(None)
        } else {
            chunk.truncate(count);
            Ok(Some((chunk, file)))
        }
    });
    let objects = LocalObjectStore::new(root.to_path_buf());
    let written = objects
        .put(body_key, Box::pin(body))
        .await
        .map_err(object_error)?;
    if written.size != expected_size || written.sha256 != expected_sha256 {
        return Err(StoreError::Conflict(
            "日志归档大小或 SHA-256 校验失败".into(),
        ));
    }
    objects
        .put(
            index_key,
            Box::pin(stream::once(async move { Ok(index_data) })),
        )
        .await
        .map_err(object_error)?;
    Ok(())
}

pub(super) async fn read_index(root: &Path, path: &Path) -> Result<Vec<u8>, StoreError> {
    let Some(key) = object_key(root, path) else {
        return Ok(tokio::fs::read(path).await?);
    };
    let objects = LocalObjectStore::new(root.to_path_buf());
    let mut body = objects.get(key).await.map_err(object_error)?;
    let mut bytes = Vec::new();
    while let Some(chunk) = body.next().await {
        bytes.extend(chunk?);
    }
    Ok(bytes)
}

pub(super) async fn read_range(
    root: &Path,
    path: &Path,
    start: u64,
    end: u64,
) -> Result<Vec<u8>, StoreError> {
    if let Some(key) = object_key(root, path) {
        return LocalObjectStore::new(root.to_path_buf())
            .get_range(key, start, end)
            .await
            .map_err(object_error);
    }
    let mut file = tokio::fs::File::open(path).await?;
    tokio::io::AsyncSeekExt::seek(&mut file, std::io::SeekFrom::Start(start)).await?;
    let len = end
        .checked_sub(start)
        .and_then(|n| n.checked_add(1))
        .ok_or_else(|| StoreError::Invalid("日志归档字节范围非法".into()))?;
    let mut bytes = vec![
        0;
        usize::try_from(len)
            .map_err(|_| StoreError::Invalid("日志归档字节范围过大".into()))?
    ];
    file.read_exact(&mut bytes).await?;
    Ok(bytes)
}
