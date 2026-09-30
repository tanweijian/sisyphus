//! 日志事件与编解码由 sisyphus-store 持有。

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

/// proto `LogEvent` 序列 → server 日志事件模型（ADR-0013）：
/// - `OutputChunk` → 输出块（stream 标记；字节 UTF-8 有损解码——SSE/JSON
///   传输面是文本，ANSI 色码原样保留）；
/// - `StepEvent`（exit_code 空）→ step start（命令回显）；Some → step end
///   （退出码 + 耗时）；步骤名 proto 不携带（v1 恒空，前端回落「步骤 N」）；
/// - `Truncated` → 截断标记（limit_bytes 取全局默认上限；dropped_bytes
///   随行携带作信息面）；
/// - 契约未知 kind（None）跳过——演进只加字段，旧事件形态不炸。
pub(crate) fn log_events_from_proto(
    batch: &sisyphus_proto::agent::LogBatch,
) -> Vec<sisyphus_store::logs::LogStreamEvent> {
    use sisyphus_proto::agent::Stream;
    use sisyphus_proto::agent::log_event::Kind as EventKind;

    batch
        .events
        .iter()
        .filter_map(|e| match e.kind.as_ref()? {
            EventKind::Output(o) => Some(sisyphus_store::logs::LogStreamEvent::Output {
                seq: e.seq,
                stream: if o.stream == Stream::Stderr as i32 {
                    sisyphus_store::logs::LogStream::Stderr
                } else {
                    sisyphus_store::logs::LogStream::Stdout
                },
                text: String::from_utf8_lossy(&o.data).into_owned(),
            }),
            EventKind::Step(s) => match s.exit_code {
                None => Some(sisyphus_store::logs::LogStreamEvent::StepStart {
                    seq: e.seq,
                    step: s.seq,
                    name: String::new(),
                    command: s.command.clone(),
                    started_at: s.step_started_at_ms,
                }),
                Some(exit_code) => Some(sisyphus_store::logs::LogStreamEvent::StepEnd {
                    seq: e.seq,
                    step: s.seq,
                    exit_code: Some(exit_code),
                    duration_ms: s.step_ended_at_ms - s.step_started_at_ms,
                }),
            },
            EventKind::Truncated(t) => Some(sisyphus_store::logs::LogStreamEvent::Truncated {
                seq: e.seq,
                limit_bytes: sisyphus_store::logs::DEFAULT_LOG_LIMIT_BYTES,
                dropped_bytes: t.dropped_bytes,
            }),
        })
        .collect()
}
