//! 日志事件、运行期 chunk 与终态归档。

pub mod agent_log_buffers;
pub mod chunks;
pub mod codec;
pub mod contract;
mod local_archive;
pub mod log_archives;
pub mod postgres;

use sisyphus_storage::database::StoreError;

pub use chunks::BuildLogStore;
/// SQLite-era name kept for callers outside the REST storage boundary.
pub type SqliteLogStore = BuildLogStore;
pub use codec::*;
pub use contract::{LogChunk, LogLocation, LogStore};
pub use log_archives::{ArchiveIndex, ArchiveStatus, LocalLogArchiveStore};
