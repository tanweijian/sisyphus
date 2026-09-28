//! 现有存储错误与时间工具的兼容导出。SQLite 的池、查询辅助和迁移位于 `sqlite`。

pub use crate::sqlite::{BACKUPS_DIR, DB_FILE_NAME, StoreError, bootstrap, now_ms};
pub(crate) use crate::sqlite::{is_busy, is_unique_violation};
