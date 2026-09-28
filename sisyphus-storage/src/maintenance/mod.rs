//! 跨产物和日志的保留策略及一致性检查。

#[path = "../sqlite/maintenance/cleanup.rs"]
pub mod cleanup;
#[path = "../sqlite/maintenance/consistency.rs"]
pub mod consistency;

/// 本地产物默认保留天数。
pub const DEFAULT_RETENTION_DAYS: i64 = 30;

use crate::database::{StoreError, now_ms};

pub use cleanup::{
    CLEANUP_INTERVAL, CleanupReport, delete_build_data, delete_build_data_with_s3,
    run_daily_cleanup, run_daily_cleanup_with_s3, sweep,
};
pub use consistency::{ConsistencyBacklog, ConsistencyFinding, ConsistencyReport};
