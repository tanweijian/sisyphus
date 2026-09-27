//! 持久化构建触发上下文的共享格式。

use serde::{Deserialize, Serialize};

/// 三类触发源共用的构建上下文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerDetail {
    /// 触发人。
    pub by: String,
    /// Git 分支。
    pub branch: Option<String>,
    /// Git commit SHA。
    pub commit: Option<String>,
    /// SVN revision。
    pub revision: Option<String>,
    /// 手动触发的参数覆盖。
    pub params: Vec<ParameterOverride>,
}

/// 手动输入的单个参数覆盖。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParameterOverride {
    /// 参数名。
    pub name: String,
    /// 覆盖值的字符串表示。
    pub value: String,
}

/// 从完整的持久化触发详情中读取触发人；损坏数据返回空串。
pub fn trigger_by(detail: &str) -> String {
    serde_json::from_str::<TriggerDetail>(detail)
        .map(|detail| detail.by)
        .unwrap_or_default()
}
