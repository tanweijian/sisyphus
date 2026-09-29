//! Server 侧构建终态操作：落库成功后记录一次指标。

use crate::metrics::record_build_terminal;
use sisyphus_persistence::database::StoreError;
use sisyphus_persistence::execution::{BuildRepo, BuildStatus};

/// 条件状态更新；只有本次进入终态才记录指标。
pub(crate) async fn transition(
    repo: &BuildRepo,
    id: i64,
    to: BuildStatus,
    now: i64,
) -> Result<bool, StoreError> {
    let outcome = repo.transition_with_terminal(id, to, now).await?;
    if let Some(duration_ms) = outcome.terminal_duration_ms {
        record_build_terminal(to.as_str(), duration_ms);
    }
    Ok(outcome.changed)
}

/// fail-fast 事务提交后，仅为真正迁入 failed 的构建记录指标。
pub(crate) async fn fail_fast_cascade(
    repo: &BuildRepo,
    build_id: i64,
    failed_stage_index: i32,
    now: i64,
) -> Result<(), StoreError> {
    if let Some(duration_ms) = repo
        .fail_fast_cascade_with_terminal(build_id, failed_stage_index, now)
        .await?
    {
        record_build_terminal(BuildStatus::Failed.as_str(), duration_ms);
    }
    Ok(())
}
