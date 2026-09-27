//! 构建与任务运行状态的持久化。

pub mod builds;
pub mod jobs;

use crate::database::{StoreError, is_busy, is_unique_violation, now_ms};
