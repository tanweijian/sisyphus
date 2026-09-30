//! 用户级流水线收藏仓储（票 #137）。

use crate::execution::builds::BuildStatus;

/// 收藏清单行；最近构建字段由同一查询关联，避免工作台逐条请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FavoriteRow {
    /// 项目名。
    pub project: String,
    /// 流水线名。
    pub pipeline: String,
    /// 收藏时间（Unix 毫秒）。
    pub added_at: i64,
    /// 最近构建号；从未构建为空。
    pub latest_number: Option<i64>,
    /// 最近构建状态；从未构建为空。
    pub latest_status: Option<BuildStatus>,
    /// 最近构建开始时间。
    pub latest_started_at: Option<i64>,
    /// 最近构建结束时间。
    pub latest_finished_at: Option<i64>,
}
