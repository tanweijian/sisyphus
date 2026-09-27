//! 构建产物的元数据、字节与删除生命周期。

pub mod contract;
pub mod deletions;
pub mod repository;

/// 本地产物目录名。
pub const ARTIFACTS_DIR: &str = "artifacts";

use crate::database::{StoreError, now_ms};

pub use contract::{
    ArtifactBackend, ArtifactMeta, ArtifactMetaRepo, ArtifactState, ArtifactStore, ByteStream,
};
pub use repository::{
    ARTIFACT_NAME_MAX, LocalDiskArtifactStore, SqliteArtifactMetaRepo, validate_artifact_name,
};
