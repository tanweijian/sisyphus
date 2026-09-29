//! 日志事件与编解码由 sisyphus-persistence 持有。

pub use sisyphus_persistence::logs::*;

/// SSE 层合成的任务终态事件；不落库。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct JobEndEvent {
    /// 事件类型（恒为 `job_end`）。
    #[serde(rename = "type")]
    pub kind: String,
    /// 末尾日志 seq + 1。
    pub seq: u64,
    /// 任务终态。
    pub status: String,
    /// 退出码（可空）。
    pub exit_code: Option<i32>,
}

impl JobEndEvent {
    /// 从任务行状态合成 SSE 事件。
    pub fn new(seq: u64, status: &str, exit_code: Option<i32>) -> Self {
        Self {
            kind: "job_end".into(),
            seq,
            status: status.into(),
            exit_code,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::JobEndEvent;

    #[test]
    fn job_end_sse_shape_matches_frontend_contract() {
        let end = JobEndEvent::new(8, "failed", Some(2));
        assert_eq!(
            serde_json::to_string(&end).unwrap(),
            r#"{"type":"job_end","seq":8,"status":"failed","exit_code":2}"#
        );
    }
}
