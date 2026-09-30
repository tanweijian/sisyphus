//! Identity and audit models shared with business repositories.

/// 会话行（认证路径消费的视图）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRow {
    /// 属主用户 id。
    pub user_id: i64,
    /// 创建时间（Unix 毫秒）。
    pub created_at: i64,
    /// 过期时间（Unix 毫秒，滑动顺延）。
    pub expires_at: i64,
    /// 是否「保持登录」会话（票 #114）：true → 30 天滑动 + cookie 带 Max-Age；
    /// false → 7 天滑动 + 会话级 cookie（无 Max-Age）。中间件按本字段决定
    /// 滑动 TTL 与续发 cookie 形态。
    pub remember_me: bool,
}
