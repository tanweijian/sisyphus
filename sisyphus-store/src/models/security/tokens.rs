//! Identity and audit models shared with business repositories.

/// PAT 行（认证路径与列表共用视图；`token_hash` 不出 API 面）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatRow {
    /// 行 id（吊销端点的路径参数）。
    pub id: i64,
    /// 属主用户 id（权限 = owner 本人）。
    pub user_id: i64,
    /// 令牌名（用户起的管理名）。
    pub name: String,
    /// token 值的 SHA-256 十六进制（明文永不落库）。
    pub token_hash: String,
    /// 过期时间（Unix 毫秒；`None` = 永不过期）。
    pub expires_at: Option<i64>,
    /// 创建时间（Unix 毫秒）。
    pub created_at: i64,
}
