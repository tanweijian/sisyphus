//! 构建产物的元数据、字节与删除生命周期。

pub mod contract;
pub mod deletions;
/// Coordinated upload, publication, retry and download behavior.
pub mod publication;
pub mod repository;

/// 本地产物目录名。
pub const ARTIFACTS_DIR: &str = "artifacts";

use crate::database::{StoreError, now_ms};

pub use contract::{
    ArtifactBackend, ArtifactMeta, ArtifactMetaRepo, ArtifactState, ArtifactStore, ByteStream,
};
pub use repository::{
    ARTIFACT_NAME_MAX, ArtifactMetadataRepo, LocalDiskArtifactStore, validate_artifact_name,
};
/// SQLite-era name kept for callers outside the REST storage boundary.
pub type SqliteArtifactMetaRepo = ArtifactMetadataRepo;

/// PostgreSQL artifact metadata.
pub mod postgres;
/// PostgreSQL deletion metadata.
pub mod postgres_deletions;
