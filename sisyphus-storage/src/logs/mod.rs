//! 日志事件、运行期 chunk 与终态归档。

#[path = "../sqlite/logs/agent_log_buffers.rs"]
pub mod agent_log_buffers;
#[path = "../sqlite/logs/chunks.rs"]
pub mod chunks;
pub mod codec;
pub mod contract;
#[path = "../sqlite/logs/log_archives.rs"]
mod log_archives;

use crate::database::{StoreError, now_ms};

pub use chunks::BuildLogStore;
/// SQLite-era name kept for callers outside the REST storage boundary.
pub type SqliteLogStore = BuildLogStore;
pub use codec::*;
pub use contract::{LogChunk, LogLocation, LogStore};
pub use log_archives::{ArchiveIndex, ArchiveStatus, LocalLogArchiveStore};
