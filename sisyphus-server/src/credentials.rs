//! 持久化凭据的哈希与随机标识。

use argon2::password_hash::rand_core::{OsRng, RngCore};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use base64ct::{Base64UrlUnpadded, Encoding};
use sha2::{Digest, Sha256};

/// 缺省（未勾选「保持登录」）会话的服务端存活时长：7 天滑动过期（毫秒；
/// 认证通过即顺延）。cookie 为会话级（无 Max-Age，关浏览器即失效），服务端
/// 7 天滑动是过期清理面（票 #114）。
pub const SESSION_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// 「保持登录」会话存活时长：30 天滑动过期（毫秒；票 #114，登录勾选
/// remember_me 时启用——cookie 带 30 天 Max-Age，关浏览器再开仍登录）。
pub const REMEMBER_ME_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// 固定参数实例（OWASP：m=19MiB/t=2/p=1）。
fn argon2id() -> Argon2<'static> {
    let params = Params::new(19_456, 2, 1, None).expect("合法 OWASP 参数");
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

/// 哈希密码（argon2id，随机盐，返回 PHC 字符串）。
///
/// 失败只可能是 OS 随机源故障（系统级异常），按不可恢复处理。
pub async fn hash_password(password: &str) -> String {
    let password = password.to_string();
    tokio::task::spawn_blocking(move || hash_password_blocking(&password))
        .await
        .expect("spawn_blocking joiner 不 panic")
}

/// [`hash_password`] 的同步形态（spawn_blocking 的载荷；调用侧自担阻塞）。
pub fn hash_password_blocking(password: &str) -> String {
    let salt = SaltString::generate(&mut OsRng);
    argon2id()
        .hash_password(password.as_bytes(), &salt)
        .expect("固定合法参数下的哈希不应失败")
        .to_string()
}

/// 校验密码与 PHC 哈希是否匹配；哈希串形态非法视为不匹配（不 panic，
/// 库里出现过脏数据时表现为认证失败）。
pub async fn verify_password(password: &str, phc: &str) -> bool {
    let password = password.to_string();
    let phc = phc.to_string();
    tokio::task::spawn_blocking(move || {
        let Ok(parsed) = PasswordHash::new(&phc) else {
            return false;
        };
        argon2id()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
    .await
    .expect("spawn_blocking joiner 不 panic")
}

/// 生成新 session id：32 随机字节 base64url 无填充（43 字符）。
pub fn generate_session_id() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    Base64UrlUnpadded::encode_string(&bytes)
}

/// Setup 启动令牌：43 个随机大小写字母或数字，不含下划线。
/// 62 种字符独立均匀采样，随机强度为 43 × log2(62) ≥ 256 位。
pub(crate) fn generate_setup_token() -> String {
    const ALPHABET: &[u8; 62] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    const TOKEN_LEN: usize = 43;
    let mut token = String::with_capacity(TOKEN_LEN);
    let mut bytes = [0u8; 64];
    loop {
        OsRng.fill_bytes(&mut bytes);
        for byte in bytes {
            // 248 = 62 × 4；拒绝剩余值，避免取模产生采样偏差。
            if byte < 248 {
                token.push(ALPHABET[byte as usize % ALPHABET.len()] as char);
                if token.len() == TOKEN_LEN {
                    return token;
                }
            }
        }
    }
}

/// session id 的落库/查询形态：SHA-256 十六进制（64 字符）。
pub fn session_id_hash(session_id: &str) -> String {
    sha256_hex(session_id)
}

/// API token 的落库/查询形态：SHA-256 十六进制（64 字符）。
///
/// 与 session id 同纪律：库里只存哈希——DB 泄露拿不到可用凭据；认证时
/// 以呈上的 token 现算哈希查行（吊销 = 行不在，过期 = 行在但不放行）。
pub fn token_hash(token: &str) -> String {
    sha256_hex(token)
}

/// 字符串的 SHA-256 十六进制（session id 与 API token 哈希的共用实现）。
fn sha256_hex(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    hex(&digest)
}

/// 字节转小写十六进制。
fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// API token 族（ADR-0014：两族不混用）。
///
/// 基座（生成/哈希/校验）共享，族由前缀区分——令牌值出现在日志/issue 时
/// 一眼可辨，且两族凭据互不能串用（PAT 不进 Agent 认证面，反之亦然）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenFamily {
    /// 个人访问令牌（用户为脚本/CLI 调 REST API 生成，Bearer 提交，
    /// 权限 = owner 本人）。
    Pat,
    /// Agent 令牌（构建机通道认证；签发/吊销管理面随 Agent 批次接线，
    /// 基座本票已就绪）。
    Agent,
}

impl TokenFamily {
    /// 族前缀：PAT `sis_`、Agent `sisa_`（前缀字符集保证互不为前缀）。
    pub fn prefix(self) -> &'static str {
        match self {
            Self::Pat => "sis_",
            Self::Agent => "sisa_",
        }
    }
}

/// 生成族内新令牌：族前缀 + 32 随机字节 base64url 无填充
/// （`sis_`/`sisa_` + 43 字符）。
pub fn generate_token(family: TokenFamily) -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    format!(
        "{}{}",
        family.prefix(),
        Base64UrlUnpadded::encode_string(&bytes)
    )
}

/// Agent 一次性注册码的前缀（ADR-0007：管理员建条目即得、Agent 凭码换
/// 长期 token；本批建条目即签发 token，注册码仍生成并仅存哈希——注册码
/// 换 token 流程随 Agent 批次，前缀取值域先行）。
pub const REGISTER_CODE_PREFIX: &str = "sisa_reg_";

/// 生成 Agent 一次性注册码（`sisa_reg_` + 32 随机字节 base64url 无填充）。
///
/// 与 token 同纪律：明文只在建条目响应出现一次，库里只存其 SHA-256
/// （[`token_hash`] 共用实现）。
pub fn generate_register_code() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    format!(
        "{}{}",
        REGISTER_CODE_PREFIX,
        Base64UrlUnpadded::encode_string(&bytes)
    )
}

/// 按前缀识别令牌族；非本系统前缀返回 `None`（认证面按族放行，
/// 它族/无前缀值一律不认）。
pub fn token_family(token: &str) -> Option<TokenFamily> {
    if token.starts_with(TokenFamily::Pat.prefix()) {
        Some(TokenFamily::Pat)
    } else if token.starts_with(TokenFamily::Agent.prefix()) {
        Some(TokenFamily::Agent)
    } else {
        None
    }
}

#[cfg(test)]
mod compatibility_tests {
    use super::*;

    #[tokio::test]
    async fn verifies_existing_phc_with_fixed_salt() {
        // Fixed Argon2id PHC in the original storage format.
        let phc = "$argon2id$v=19$m=19456,t=2,p=1$bGVnYWN5LXNhbHQtMTIzNA$S/VTkxuGTEjfn2OCCWzgQxE84hQNcD+UKQ630V8+Jbs";
        assert!(verify_password("legacy-password", phc).await);
        assert!(!verify_password("wrong-password", phc).await);
    }
}
