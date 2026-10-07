//! SMTP connection values stored in the singleton instance settings row.
//! Ciphertext is opaque to the business repository and omitted from Debug.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// SMTP 加密模式（ADR-0015：`tls` 取值域单点收敛）。
///
/// `none`=明文（不加密，仅内网/测试）、`starttls`=STARTTLS 升级（通常 587）、
/// `implicit`=隐式 TLS 全程加密（通常 465）。serde `rename_all=lowercase` 与
/// [`Self::as_str`] 一致——落库字符串与 JSON 形态同形。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SmtpTls {
    /// 明文（不加密）。
    None,
    /// STARTTLS（明文连接上升级 TLS）。
    StartTls,
    /// 隐式 TLS（连接即 TLS）。
    Implicit,
}

impl SmtpTls {
    /// 全部取值（校验与 OpenAPI 枚举共享）。
    pub const ALL: &[Self] = &[Self::None, Self::StartTls, Self::Implicit];

    /// 落库字符串形态（与 serde 名一致）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::StartTls => "starttls",
            Self::Implicit => "implicit",
        }
    }

    /// 解析落库字符串；未知值返回 `None`（调用侧按损坏处理）。
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|t| t.as_str() == s)
    }
}

/// 全局 SMTP 配置行（repo 形态；`password_ciphertext` 永不出 API 面——
/// REST GET 转脱敏 `password_set` 布尔，notify 发送路径解密即用）。
#[derive(Clone, PartialEq, Eq)]
pub struct SmtpConfigRow {
    /// SMTP 主机。
    pub host: String,
    /// SMTP 端口。
    pub port: i64,
    /// SMTP AUTH 用户名（可空——无认证）。
    pub username: Option<String>,
    /// 密码/token 的「版本字节 + nonce + 密文」形态（不透明字节；可空——无密码）。
    pub password_ciphertext: Option<Vec<u8>>,
    /// 加密模式。
    pub tls: SmtpTls,
    /// 发件人地址（邮件 From）。
    pub from_address: String,
    /// 最后写入操作人（用户名）。
    pub updated_by: String,
    /// 最后写入时间（Unix 毫秒）。
    pub updated_at: i64,
}

impl std::fmt::Debug for SmtpConfigRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SmtpConfigRow")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("tls", &self.tls)
            .field("from_address", &self.from_address)
            .field("password_set", &self.password_ciphertext.is_some())
            .finish_non_exhaustive()
    }
}
