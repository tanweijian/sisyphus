//! 日志 chunk 的定位、数据和持久化接口。
#![allow(async_fn_in_trait)]

use crate::database::StoreError;

/// 日志定位：日志行按 (build, job, attempt, seq) 定位（ADR-0013），
/// seq 在前三者组成的命名空间内单调。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogLocation {
    /// 构建 id。
    pub build_id: i64,
    /// 任务 id。
    pub job_id: i64,
    /// 第几次执行（从头重跑占新号；从失败任务重跑沿用原号 attempt+1，ADR-0006）。
    pub attempt: i32,
}

/// 一段日志 chunk：gzip 压缩的事件交织流（输出块 + 步骤生命周期事件），
/// 覆盖自 `start_seq` 起的连续 seq（终点由解压侧确定，ADR-0013）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogChunk {
    /// 本 chunk 首个事件的 seq。
    pub start_seq: u64,
    /// 压缩后的日志事件字节。
    pub compressed: Vec<u8>,
}

/// 构建日志的持久化缝（ADR-0004：Agent 端缓冲批量合并写；ADR-0013：回放+尾随）。
pub trait LogStore {
    /// 批量追加日志 chunk（断线补传时按 start_seq 去重的责任在实现）。
    async fn append(&self, loc: LogLocation, chunks: Vec<LogChunk>) -> Result<(), StoreError>;

    /// 自 `from_seq` 起读取 chunk（SSE `from=<seq>` 回放/续传与整份下载共用，
    /// ADR-0013）。返回「覆盖或晚于 `from_seq`」的 chunk：多事件 chunk 跨
    /// 游标时整块返回，事件级过滤归调用侧。
    async fn read_from(&self, loc: LogLocation, from_seq: u64)
    -> Result<Vec<LogChunk>, StoreError>;
}
