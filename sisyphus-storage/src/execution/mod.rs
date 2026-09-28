//! 构建与任务运行状态的持久化。

#[path = "../sqlite/execution/builds.rs"]
pub mod builds;
#[path = "../sqlite/execution/jobs.rs"]
pub mod jobs;

use crate::database::{StoreError, is_busy, is_unique_violation, now_ms};
