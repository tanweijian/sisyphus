//! Pipeline 定义 repo（票 B2a-T4；ADR-0006 修订版本语义）。
//!
//! 保存路径：输入先过 sisyphus-model 校验（单一事实源，schema 不解析定义
//! 内部）→ 事务内条件更新——按读到的当前 revision 做 `WHERE revision = ?`
//! 的 UPDATE，未命中即并发写冲突，回滚重试；首存 INSERT revision=1。
//! 由此并发下 revision 单调不回退、每次保存 +1。操作人为认证中间件注入的
//! 登录用户名（票 B2b-T1 起）。

/// 读回的 pipeline 定义：定义原文 + 修订版本语义字段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPipeline {
    /// 定义原文（model serde JSON 文本，与提交等价读回）。
    pub definition: String,
    /// 当前修订版本号（从 1 起）。
    pub revision: u32,
    /// 最后保存的操作人（auth 落地前为占位标识）。
    pub operator: String,
    /// 创建时间（Unix 毫秒）。
    pub created_at: i64,
    /// 最后保存时间（Unix 毫秒）。
    pub updated_at: i64,
}

/// 跨项目流水线清单项（只包含总览所需的稳定元数据）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipelineListItem {
    /// 所属项目名。
    pub project: String,
    /// 流水线名。
    pub pipeline: String,
    /// 定义最近修改时间（Unix 毫秒）。
    pub updated_at: i64,
}
