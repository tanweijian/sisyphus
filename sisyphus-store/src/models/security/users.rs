//! Identity and audit models shared with business repositories.

/// 用户行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    /// 行 id。
    pub id: i64,
    /// 用户名（唯一）。
    pub username: String,
    /// argon2id PHC 字符串（明文永不上库）。
    pub password_hash: String,
    /// 全局管理员（setup wizard 创建的首个用户即 true）。
    pub is_admin: bool,
    /// 禁用标志（禁用即时踢线由 session 删除兑现，本 repo 只管行状态）。
    pub disabled: bool,
    /// 创建时间（Unix 毫秒）。
    pub created_at: i64,
    /// 最后更新时间（Unix 毫秒）。
    pub updated_at: i64,
}
