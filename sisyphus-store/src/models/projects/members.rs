//! 项目成员 repo（票 B2b-T5，ADR-0014）：项目 × 用户 → 三档角色。
//!
//! 角色读取（授权 extractor 逐请求查库，成员变更即时生效）与整组替换
//! （PUT 语义：以提交清单为准，事务内删旧插新）。全局 admin 不落本表
//! ——隐含权限由授权层裁决，repo 只管显式成员行。

use sisyphus_model::role::Role;

/// 成员行（项目域视图：带用户名，成员管理端点直接消费）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberRow {
    /// 用户 id。
    pub user_id: i64,
    /// 用户名。
    pub username: String,
    /// 项目角色。
    pub role: Role,
}
