//! sisyphus-server 库面：Server 全部模块与组合根（ADR-0009）。
//!
//! bin（`src/main.rs`）是薄壳：解析 CLI → 合并配置（ADR-0010）→ 初始化
//! tracing（ADR-0019）→ 经 [`api::router`] 与 [`grpc::service`] 组装
//! REST + gRPC 双服务并行 serve（ADR-0005 端口合并策略推迟，各自独立监听）。
//!
//! 集成测试与二进制走同一组合根：REST 端点经 `tower::ServiceExt::oneshot`
//! 进程内驱动 [`api::router`]，不起 socket、不 spawn 进程（Spec B2a）。

pub mod api;
pub mod auth;
pub(crate) mod build_transition;
pub mod config;
pub mod credentials;
pub mod database_config;
pub mod database_runtime;
pub mod deletion;
pub mod engine;
pub mod events;
pub mod grpc;
pub mod logs;
pub mod metrics;
pub mod notify;
pub mod sched;
pub mod scm;
pub mod secrets;
pub mod setup_access;
pub mod snapshot;
#[cfg(test)]
#[path = "../tests/common/sqlite.rs"]
pub(crate) mod sqlite_fixture;
/// 持久化接口的兼容导出；实现位于 `sisyphus-storage`。
pub mod storage {
    pub use sisyphus_persistence::object_store::*;
}
/// 仓储接口的兼容导出；实现位于 `sisyphus-storage`。
pub mod store {
    pub use sisyphus_persistence::agents::UpgradePackageRepo;
    pub use sisyphus_persistence::agents::upgrade_packages::{
        PACKAGE_NAME_MAX, UpgradePackageMeta, UpgradePackageStore, validate_package_name,
    };
    pub use sisyphus_persistence::agents::{AgentVersion, PendingUpgrade};
    pub use sisyphus_persistence::artifacts::{
        ARTIFACT_NAME_MAX, ArtifactBackend, ArtifactMeta, ArtifactMetaRepo, ArtifactMetadataRepo,
        ArtifactState, ArtifactStore, ByteStream, LocalDiskArtifactStore, validate_artifact_name,
    };
    pub use sisyphus_persistence::logs::{
        ArchiveIndex, ArchiveStatus, BuildLogStore, LocalLogArchiveStore, LogChunk, LogLocation,
        LogStore,
    };
    pub use sisyphus_persistence::maintenance::{
        CLEANUP_INTERVAL, CleanupReport, ConsistencyBacklog, ConsistencyFinding, ConsistencyReport,
        delete_build_data, delete_build_data_with_s3, run_daily_cleanup, run_daily_cleanup_with_s3,
        sweep,
    };
    pub use sisyphus_persistence::object_store::s3_identity::{S3BackendIdentity, S3IdentityRepo};
    pub use sisyphus_persistence::projects::scm_credentials::ScmCredentialRepo;
    pub use sisyphus_persistence::smtp_config::{SmtpConfigRepo, SmtpTls};
    pub use sisyphus_storage::database::{StoreError, now_ms};

    pub use sisyphus_persistence::agents::sqlite as agents;
    pub use sisyphus_persistence::agents::upgrade_packages;
    pub use sisyphus_persistence::artifacts::{deletions, repository as artifacts};
    pub use sisyphus_persistence::logs::{agent_log_buffers, chunks as logs};
    pub use sisyphus_persistence::maintenance::{cleanup, consistency};
    pub use sisyphus_persistence::object_store::s3_identity;
    pub use sisyphus_persistence::projects::{
        favorites, members, pipelines, repository as projects, scm_credentials, secrets,
    };
    pub use sisyphus_persistence::security::{audit, sessions, tokens, users};
    pub use sisyphus_persistence::smtp_config;
    pub use sisyphus_storage::execution::{builds, jobs};
    pub use sisyphus_storage::projects::triggers;
}
pub mod trigger;
