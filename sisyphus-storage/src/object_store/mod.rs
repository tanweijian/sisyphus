//! 通用对象生命周期与 Local/S3 适配器（票 #178）。
//!
//! 业务对象 key 与元数据仍由调用方持有；multipart 和预签名仅在 S3 上实现。

pub mod config;
pub mod keys;
pub mod local;
pub mod s3;

use crate::database::StoreError;
pub use config::S3Config;

pub use keys::probe_key;
pub use local::LocalObjectStore;
pub use s3::{S3Client, S3PublicView};

use futures::stream::BoxStream;
use std::io;

/// An object body is transferred in bounded chunks. Stream failures remain IO errors.
pub type ObjectStream = BoxStream<'static, io::Result<Vec<u8>>>;

/// Metadata returned by a head or list operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectInfo {
    /// Full key relative to the adapter root.
    pub key: String,
    /// Stored body length.
    pub size: u64,
}

/// Content measurements obtained during a streaming write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenObject {
    /// Number of bytes written.
    pub size: u64,
    /// Lowercase SHA-256 digest.
    pub sha256: String,
}

/// Errors shared by filesystem and remote object adapters.
#[derive(Debug)]
pub enum ObjectError {
    /// Key cannot be represented safely by either adapter.
    InvalidKey(String),
    /// The requested object does not exist.
    NotFound(String),
    /// The configured remote bucket does not exist or is not visible.
    MissingBucket(String),
    /// Backend denied access.
    Access(String),
    /// Backend rejected or could not complete the operation.
    Backend(String),
    /// Local or streamed body IO failure.
    Io(io::Error),
}

impl std::fmt::Display for ObjectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidKey(m)
            | Self::NotFound(m)
            | Self::MissingBucket(m)
            | Self::Access(m)
            | Self::Backend(m) => f.write_str(m),
            Self::Io(e) => write!(f, "对象 IO 错误：{e}"),
        }
    }
}

impl std::error::Error for ObjectError {}

/// Common object lifecycle. Keys are opaque relative paths; adapters do not assign business meaning.
#[allow(async_fn_in_trait)]
pub trait ObjectStore: Send + Sync {
    /// Stream content to a key and return its size and digest.
    async fn put(&self, key: &str, body: ObjectStream) -> Result<WrittenObject, ObjectError>;
    /// Open a streaming object body.
    async fn get(&self, key: &str) -> Result<ObjectStream, ObjectError>;
    /// Read an inclusive byte range without interpreting the object format.
    async fn get_range(&self, key: &str, start: u64, end: u64) -> Result<Vec<u8>, ObjectError> {
        use futures::StreamExt;
        let expected = end
            .checked_sub(start)
            .and_then(|n| n.checked_add(1))
            .ok_or_else(|| ObjectError::InvalidKey("对象字节范围非法".into()))?;
        let mut stream = self.get(key).await?;
        let mut position = 0_u64;
        let mut result = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(ObjectError::Io)?;
            let chunk_end = position + chunk.len() as u64;
            if chunk_end > start && position <= end {
                let from = start.saturating_sub(position) as usize;
                let to = (expected - result.len() as u64).min(chunk.len() as u64 - from as u64)
                    as usize
                    + from;
                result.extend_from_slice(&chunk[from..to]);
            }
            position = chunk_end;
            if result.len() as u64 == expected {
                break;
            }
        }
        if result.len() as u64 != expected {
            return Err(ObjectError::Backend("对象字节范围超出正文".into()));
        }
        Ok(result)
    }
    /// Read object metadata, distinguishing a missing object from backend failure.
    async fn head(&self, key: &str) -> Result<ObjectInfo, ObjectError>;
    /// List objects whose keys begin with `prefix`.
    async fn list(&self, prefix: &str) -> Result<Vec<ObjectInfo>, ObjectError>;
    /// Deleting an absent object succeeds, matching S3 and the existing cleanup paths.
    async fn delete(&self, key: &str) -> Result<(), ObjectError>;

    /// Calculate a digest without buffering the complete object.
    async fn hash(&self, key: &str) -> Result<(u64, String), ObjectError> {
        use futures::StreamExt;
        use sha2::{Digest, Sha256};
        let mut body = self.get(key).await?;
        let mut hasher = Sha256::new();
        let mut size = 0_u64;
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(ObjectError::Io)?;
            hasher.update(&chunk);
            size += chunk.len() as u64;
        }
        Ok((size, format!("{:x}", hasher.finalize())))
    }
}

/// Optional S3 multipart capability; local storage deliberately does not implement it.
#[allow(async_fn_in_trait)]
pub trait MultipartObjectStore: ObjectStore {
    /// Start a multipart upload session.
    async fn create_multipart(&self, key: &str) -> Result<String, ObjectError>;
    /// Publish uploaded parts in number order.
    async fn complete_multipart(
        &self,
        key: &str,
        upload_id: &str,
        parts: &[(u32, String)],
    ) -> Result<(), ObjectError>;
    /// Abort an upload session; a missing session is already clean.
    async fn abort_multipart(&self, key: &str, upload_id: &str) -> Result<(), ObjectError>;
    /// Copy an object, using multipart copy when a single copy exceeds the limit.
    async fn copy_adaptive(
        &self,
        src: &str,
        dst: &str,
        size: u64,
        single_copy_limit: u64,
        part_size: u64,
    ) -> Result<(), ObjectError>;
}

/// Optional direct transfer capability; local storage deliberately does not implement it.
pub trait PresignedObjectStore: ObjectStore {
    /// Grant short-lived direct PUT access to one key.
    fn presign_put(&self, key: &str, expires_secs: i64) -> Result<String, ObjectError>;
    /// Grant short-lived direct GET access to one key.
    fn presign_get(&self, key: &str, expires_secs: i64) -> Result<String, ObjectError>;
    /// Grant short-lived direct upload of one part.
    fn presign_upload_part(
        &self,
        key: &str,
        upload_id: &str,
        part_number: u32,
        expires_secs: i64,
    ) -> Result<String, ObjectError>;
}

/// Reject absolute paths, traversal, and platform-specific separators on either backend.
pub fn validate_object_key(key: &str) -> Result<(), ObjectError> {
    if key.is_empty()
        || key.starts_with('/')
        || key.contains('\\')
        || key.chars().any(char::is_control)
        || key
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(ObjectError::InvalidKey(format!("对象 key 非法：{key}")));
    }
    Ok(())
}

/// 存储面错误（启动校验 / 连接自检）。错误正文不含凭据。
#[derive(Debug)]
pub enum StorageError {
    /// 配置或 TLS 材料非法。
    Config(String),
    /// 凭据被拒绝。
    Credentials(String),
    /// bucket 不存在或不可见。
    MissingBucket(String),
    /// 对象不存在（与 bucket 不存在区分）。
    MissingObject(String),
    /// S3 协议/响应不符合契约。
    Protocol(String),
    /// 远端 S3 其它错误。
    S3 {
        /// HTTP 状态。
        status: u16,
        /// S3 错误码（可空）。
        code: String,
        /// 不含凭据的说明。
        message: String,
    },
    /// 身份表。
    Store(StoreError),
    /// HTTP 传输。
    Transport(String),
}

impl StorageError {
    pub(crate) fn from_reqwest(err: reqwest::Error) -> Self {
        // URL 可能含 bucket/key，但不含签名查询（本客户端走头签名）。
        Self::Transport(format!("S3 请求失败：{err}"))
    }
}

impl From<StoreError> for StorageError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

impl std::fmt::Display for StorageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Config(m)
            | Self::Credentials(m)
            | Self::MissingBucket(m)
            | Self::MissingObject(m)
            | Self::Protocol(m)
            | Self::Transport(m) => {
                write!(f, "{m}")
            }
            Self::S3 {
                status,
                code,
                message,
            } => {
                if code.is_empty() {
                    write!(f, "S3 错误 {status}：{message}")
                } else {
                    write!(f, "S3 错误 {status}/{code}：{message}")
                }
            }
            Self::Store(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for StorageError {}

/// 单步连接自检结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionCheck {
    /// 操作名（put/head/range_get/copy/multipart_upload/multipart_copy/delete）。
    pub op: String,
    /// 是否成功。
    pub ok: bool,
    /// 失败说明（不含凭据）。
    pub detail: Option<String>,
}

/// 管理员显式测试报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionTestReport {
    /// 全部步骤成功。
    pub ok: bool,
    /// 逐步结果。
    pub checks: Vec<ConnectionCheck>,
}
