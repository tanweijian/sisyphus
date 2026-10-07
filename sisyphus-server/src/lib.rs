//! sisyphus-server 库面：Server 全部模块与组合根（ADR-0009）。
//!
//! bin（`src/main.rs`）是薄壳：解析 CLI → 合并配置（ADR-0010）→ 初始化
//! tracing（ADR-0019）→ 经 [`Server`] 装配进程能力，再由 [`api::router`] 与
//! [`grpc::service`] 接收各自窄状态并行服务
//! REST + gRPC 双服务并行 serve（ADR-0005 端口合并策略推迟，各自独立监听）。
//!
//! 集成测试与二进制走同一组合根：REST 端点经 `tower::ServiceExt::oneshot`
//! 进程内驱动 [`api::router`]，不起 socket、不 spawn 进程（Spec B2a）。

mod agent_protocol;
mod agents;
pub mod api;
pub mod auth;
mod build_storage;
pub(crate) mod build_transition;
pub mod config;
pub mod credentials;
pub mod database_config;
pub mod deletion;
pub mod directories;
pub mod engine;
pub mod events;
mod execution;
pub mod grpc;
mod identity;
pub mod log_events;
mod management;
pub mod metrics;
pub mod notify;
mod objects;
mod pat;
pub mod postgres;
pub mod sched;
pub mod scm;
pub mod security;
mod server;
mod setup;
pub mod setup_access;
pub mod snapshot;
#[cfg(test)]
#[path = "../tests/common/sqlite.rs"]
pub(crate) mod sqlite_fixture;
mod transfer;
pub mod trigger;

pub use server::Server;

#[cfg(test)]
#[path = "../tests/common/tempdir.rs"]
pub(crate) mod test_tempdir;
