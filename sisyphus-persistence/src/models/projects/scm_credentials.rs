//! 项目 SCM 凭据 repo（B5-T3，ADR-0015/0016）：加密密文落库面。
//!
//! 与 0005 secrets 同款「值只写不读」纪律：repo 只提供 [`ScmCredentialRepo::set`]
//! （建/覆写/清）与 [`ScmCredentialRepo::get`]（取 username + 密文，探测路径解密
//! 用）——无明文读路径，REST 面亦无读值端点（与机密同面）。`password_ciphertext`
//! 密文由 Server 产出，repo 当不透明字节落库/读回；
//! `username` 非机密（svn `--username` 进 args、git ASKPASS 读 env），明文落库。
//!
//! 一项目一份（`project_id` 主键）：[`ScmCredentialRepo::set`] 两参数皆空 = 删行（清凭据），
//! 否则整份替换（PUT 语义：username 与 password 一并落到新值，未给者置空）。
//! 探测路径经 [`ScmCredentialRepo::get`] 取密文后解密即弃，明文不在任何模块留存。

/// SCM 凭据行（repo 内部形态；`password_ciphertext` 永不出 API 面）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScmCredentialRow {
    /// 属主项目 id（主键）。
    pub project_id: i64,
    /// 用户名（非机密，明文；可空——仅密码凭据少见但允许）。
    pub username: Option<String>,
    /// 密码/token 的「版本字节 + nonce + 密文」形态（不透明字节；可空——
    /// 仅用户名凭据）。
    pub password_ciphertext: Option<Vec<u8>>,
    /// 最后写入操作人（用户名）。
    pub updated_by: String,
    /// 最后写入时间（Unix 毫秒）。
    pub updated_at: i64,
}
