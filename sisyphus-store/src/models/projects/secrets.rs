//! 项目机密 repo（票 B2b-T6，ADR-0015）：加密密文落库面。
//!
//! 值只写不读：repo 只提供 建/覆写（upsert）、列名、删——没有任何读值
//! 路径（REST 面亦然，值永无读端点）。ciphertext 形态（版本字节 + nonce +
//! 密文）由 Server 产出，repo 只当不透明字节落库
//! 读回——(project_id, name) 唯一以覆写语义呈现（ON CONFLICT DO UPDATE：
//! 覆写保留 created_at、更新 updated_by/updated_at）。updated_by 为操作人
//! 实名（与 pipeline operator 同纪律，票 B2b-T5）。

/// 机密行（repo 内部形态；`ciphertext` 永不出 API 面）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretRow {
    /// 行 id。
    pub id: i64,
    /// 属主项目 id。
    pub project_id: i64,
    /// 机密名（env 键字符集，API 层校验）。
    pub name: String,
    /// 「版本字节 + nonce + 密文」形态的加密值（不透明字节）。
    pub ciphertext: Vec<u8>,
    /// 最后写入/覆写的操作人（用户名）。
    pub updated_by: String,
    /// 首写时间（覆写保留；Unix 毫秒）。
    pub created_at: i64,
    /// 最后写入时间（Unix 毫秒）。
    pub updated_at: i64,
}
