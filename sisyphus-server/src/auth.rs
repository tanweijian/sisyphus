//! 认证域逻辑（ADR-0014，票 B2b-T1/T2/T3/T5）：argon2id 密码哈希、session id
//! 原语、登录限流器、API token 基座与项目三档角色权限矩阵（policy）。
//!
//! 本模块只承载纯逻辑（可单测、不依赖 axum）；REST 面（端点与认证中间件、
//! 授权 extractor）在 [`crate::api::auth`] 与 [`crate::api::policy`]。
//!
//! - 密码：argon2id，OWASP 参数 m=19MiB/t=2/p=1（`19_456` KiB）；落库形态
//!   为 PHC 字符串（自带参数与盐，校验侧无需另存参数）。哈希/校验是
//!   CPU 密集操作（~几十毫秒），经 `spawn_blocking` 移出异步执行器。
//! - session id：32 随机字节 base64url 无填充（43 字符，取值域不含 `=`，
//!   可安全出现在 Cookie 值里）；库里只存其 SHA-256 十六进制——DB 泄露
//!   ≠ 会话劫持。
//! - API token 基座（票 B2b-T3）：族前缀 + 32 随机字节 base64url、库里只
//!   存 SHA-256。PAT（`sis_`）本票落地；Agent token（`sisa_`）复用同一
//!   基座，签发/吊销管理面随 Agent 批次。

use sisyphus_model::role::{Permission as ModelPermission, Role as ModelRole};

pub use sisyphus_storage::security::credentials::*;

use crate::store::StoreError;

/// Server 公开的项目角色；值域由 `sisyphus-model` 定义。
/// 保留原有 `Role::parse -> StoreError` 接口。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    /// 只读。
    Viewer,
    /// 可触发和管理构建。
    Runner,
    /// 可管理项目。
    Admin,
}

impl From<ModelRole> for Role {
    fn from(role: ModelRole) -> Self {
        match role {
            ModelRole::Viewer => Self::Viewer,
            ModelRole::Runner => Self::Runner,
            ModelRole::Admin => Self::Admin,
        }
    }
}

impl From<Role> for ModelRole {
    fn from(role: Role) -> Self {
        match role {
            Role::Viewer => Self::Viewer,
            Role::Runner => Self::Runner,
            Role::Admin => Self::Admin,
        }
    }
}

impl Role {
    /// 落库和 API 使用的稳定文本。
    pub fn as_str(self) -> &'static str {
        ModelRole::from(self).as_str()
    }

    /// 从落库文本解析；未知值沿用原有的数据库列解码错误。
    pub fn parse(value: &str) -> Result<Self, StoreError> {
        ModelRole::parse(value).map(Self::from).map_err(|message| {
            StoreError::Db(sqlx::Error::ColumnDecode {
                index: "role".into(),
                source: message.into(),
            })
        })
    }

    /// 是否满足该项目动作的最低角色档位。
    pub fn satisfies(self, permission: Permission) -> bool {
        ModelRole::from(self).satisfies(ModelPermission::from(permission))
    }
}

/// Server 公开的项目授权动作档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Permission {
    /// 查看项目及其数据。
    View,
    /// 触发、取消及重跑构建。
    Run,
    /// 管理项目及其成员和配置。
    Manage,
}

impl From<Permission> for ModelPermission {
    fn from(permission: Permission) -> Self {
        match permission {
            Permission::View => Self::View,
            Permission::Run => Self::Run,
            Permission::Manage => Self::Manage,
        }
    }
}

impl Permission {
    /// 允许此动作的最低项目角色。
    pub fn min_role(self) -> Role {
        ModelPermission::from(self).min_role().into()
    }
}

/// 会话 cookie 名（固定，ADR-0014）。
pub const SESSION_COOKIE_NAME: &str = "sisyphus_session";
/// 「保持登录」cookie 的 Max-Age（秒），与服务端 TTL 同窗口。
pub const REMEMBER_ME_MAX_AGE_SECS: u64 = (REMEMBER_ME_TTL_MS / 1000) as u64;
/// 密码最小长度（无复杂度规则、无强制过期，ADR-0014）。
pub const MIN_PASSWORD_LEN: usize = 8;

/// 按「保持登录」标志选择服务端会话滑动 TTL。
pub fn session_ttl_ms(remember_me: bool) -> i64 {
    if remember_me {
        REMEMBER_ME_TTL_MS
    } else {
        SESSION_TTL_MS
    }
}

/// 登录限流的失败阈值：连续 5 次失败进入冷却（ADR-0014）。
pub const LOGIN_FAILURE_THRESHOLD: u32 = 5;

/// 冷却起始时长（第 1 次触发）。
const LOGIN_COOLDOWN_BASE_MS: i64 = 60 * 1000;
/// 冷却时长封顶（连续触发翻倍递增、封顶 15 分钟，ADR-0014）。
const LOGIN_COOLDOWN_MAX_MS: i64 = 15 * 60 * 1000;

/// 登录限流器（票 B2b-T2，ADR-0014）：进程内内存状态，per-IP 与
/// per-username 双键独立计数（键拼装收在本模块，调用侧只给原始 IP /
/// 用户名）。
///
/// - 连续失败达到 [`LOGIN_FAILURE_THRESHOLD`] 进入冷却，时长随连续触发
///   翻倍递增、封顶 15 分钟；冷却结束后放行（再失败即触发更长冷却）。
/// - 成功登录清零（删键：失败计数与递增档位一并清）。
/// - 重启即清：不落库、不持久锁定——避免恶意以失败登录锁死他人账号
///   （受害者换个入口/等重启即恢复，代价是攻击者重获尝试窗口，取舍
///   见 ADR-0014）。
/// - 时间一律由调用侧传入（Unix 毫秒，与 store 层同纪），假时钟可驱动
///   全部行为；锁内无 await，短临界区不等 IO。
#[derive(Debug, Clone, Default)]
pub struct LoginRateLimiter {
    entries: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, Entry>>>,
}

/// 单键记账：连续失败数 + 冷却档位 + 冷却截止。
#[derive(Debug)]
struct Entry {
    failures: u32,
    triggers: u32,
    blocked_until_ms: i64,
}

impl Entry {
    fn new() -> Self {
        Self {
            failures: 0,
            triggers: 0,
            blocked_until_ms: 0,
        }
    }

    /// 当前档位的冷却时长：base × 2^(triggers-1)，封顶 15 分钟。
    fn cooldown_ms(&self) -> i64 {
        let shift = self.triggers.saturating_sub(1).min(31);
        LOGIN_COOLDOWN_BASE_MS
            .saturating_mul(1i64 << shift)
            .min(LOGIN_COOLDOWN_MAX_MS)
    }
}

/// per-IP 键（前缀命名空间收在限流器一侧）。
fn ip_key(ip: &str) -> String {
    format!("ip:{ip}")
}

/// per-username 键。
fn user_key(username: &str) -> String {
    format!("user:{username}")
}

impl LoginRateLimiter {
    /// 新建限流器（空状态）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 登录尝试前的双键检查：任一键冷却中则返回剩余毫秒（调用侧回 429）。
    pub fn check_login(&self, ip: &str, username: &str, now_ms: i64) -> Option<i64> {
        let entries = self.entries.lock().expect("限流器锁不中毒");
        [ip_key(ip), user_key(username)]
            .into_iter()
            .filter_map(|key| {
                let entry = entries.get(&key)?;
                (entry.blocked_until_ms > now_ms).then(|| entry.blocked_until_ms - now_ms)
            })
            .min()
    }

    /// 记一次登录失败：双键各记一笔；连续失败达到阈值且当前不在冷却则
    /// 进入冷却（档位递增）。冷却期间的请求在 [`Self::check_login`] 已被
    /// 拦，正常到不了这里。
    pub fn record_login_failure(&self, ip: &str, username: &str, now_ms: i64) {
        let mut entries = self.entries.lock().expect("限流器锁不中毒");
        for key in [ip_key(ip), user_key(username)] {
            let entry = entries.entry(key).or_insert_with(Entry::new);
            entry.failures = entry.failures.saturating_add(1);
            if entry.failures >= LOGIN_FAILURE_THRESHOLD && entry.blocked_until_ms <= now_ms {
                entry.triggers += 1;
                entry.blocked_until_ms = now_ms + entry.cooldown_ms();
            }
        }
    }

    /// 记一次登录成功：双键整条清零（失败计数与递增档位一并清）。
    pub fn record_login_success(&self, ip: &str, username: &str) {
        let mut entries = self.entries.lock().expect("限流器锁不中毒");
        entries.remove(&ip_key(ip));
        entries.remove(&user_key(username));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn hash_produces_owasp_phc_and_verifies() {
        let phc = hash_password("correct horse battery").await;
        assert!(
            phc.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
            "PHC: {phc}"
        );

        assert!(verify_password("correct horse battery", &phc).await);
        assert!(!verify_password("wrong password", &phc).await);
    }

    #[tokio::test]
    async fn hash_salts_each_call_and_malformed_hash_fails_closed() {
        let a = hash_password("same password").await;
        let b = hash_password("same password").await;
        assert_ne!(a, b, "随机盐：同密码两次哈希不同");

        // 非法哈希串：false 而非 panic（脏数据表现为认证失败）。
        assert!(!verify_password("x", "not-a-phc-string").await);
    }

    #[test]
    fn session_id_is_43_url_safe_chars_and_hash_is_sha256_hex() {
        let id = generate_session_id();
        assert_eq!(id.len(), 43, "32 字节 base64url 无填充 = 43 字符");
        assert!(
            id.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
            "URL 安全字母表（不含 = / +）：{id}"
        );

        // 确定性 + 已知向量：SHA-256("abc")。
        assert_eq!(session_id_hash("abc"), SESSION_ID_HASH_OF_ABC);
        assert_eq!(session_id_hash("abc").len(), 64);
    }

    /// SHA-256("abc") 的十六进制（标准向量，钉住「确为 SHA-256」）。
    const SESSION_ID_HASH_OF_ABC: &str =
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn token_generation_carries_family_prefix_and_url_safe_body() {
        for (family, prefix) in [(TokenFamily::Pat, "sis_"), (TokenFamily::Agent, "sisa_")] {
            let token = generate_token(family);
            assert!(token.starts_with(prefix), "{token}");
            let body = &token[prefix.len()..];
            assert_eq!(
                body.len(),
                43,
                "32 字节 base64url 无填充 = 43 字符：{token}"
            );
            assert!(
                body.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
                "URL 安全字母表（不含 = / +）：{token}"
            );
        }

        // 随机性：两次生成不同（32 字节随机碰撞概率上不可达）。
        assert_ne!(
            generate_token(TokenFamily::Pat),
            generate_token(TokenFamily::Pat)
        );
    }

    #[test]
    fn token_hash_is_sha256_hex_and_same_discipline_as_session() {
        let token = generate_token(TokenFamily::Pat);
        let hash = token_hash(&token);
        assert_eq!(hash.len(), 64);
        assert!(
            hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "十六进制：{hash}"
        );
        // 库里永远不是原值；与 session id 同一 SHA-256 纪律（共用实现）。
        assert_ne!(hash, token);
        assert_eq!(token_hash("abc"), SESSION_ID_HASH_OF_ABC);
        assert_eq!(token_hash("abc"), session_id_hash("abc"));
    }

    #[test]
    fn token_family_recognizes_both_prefixes_and_rejects_others() {
        assert_eq!(token_family("sis_deadbeef"), Some(TokenFamily::Pat));
        assert_eq!(token_family("sisa_deadbeef"), Some(TokenFamily::Agent));
        // 前缀字符集保证互不为前缀：PAT 值不识别成 Agent 族，反之亦然。
        assert_eq!(
            token_family(&generate_token(TokenFamily::Pat)),
            Some(TokenFamily::Pat)
        );
        assert_eq!(
            token_family(&generate_token(TokenFamily::Agent)),
            Some(TokenFamily::Agent)
        );
        for foreign in ["ghp_deadbeef", "sis-deadbeef", "sisadbeef", "", "bearer"] {
            assert_eq!(token_family(foreign), None, "{foreign} 不应识别为任何族");
        }
        // 注册码是 Agent 族内的独立取值域（`sisa_reg_` 前缀仍在 `sisa_`
        // 族内，但通道认证只查 token_hash 列——注册码哈希落的是
        // register_code_hash 列，永远过不了通道认证）。
        assert_eq!(
            token_family(REGISTER_CODE_PREFIX),
            Some(TokenFamily::Agent),
            "注册码属 Agent 凭据族（前缀子集），但非有效通道 token"
        );
    }

    #[test]
    fn register_code_carries_prefix_and_hashes_like_token() {
        let code = generate_register_code();
        assert!(code.starts_with(REGISTER_CODE_PREFIX), "{code}");
        let body = &code[REGISTER_CODE_PREFIX.len()..];
        assert_eq!(body.len(), 43, "32 字节 base64url 无填充 = 43 字符");
        // 与 token 同纪律：库里只存 SHA-256，明文仅在创建响应出现一次。
        assert_eq!(token_hash(&code).len(), 64);
        assert_ne!(token_hash(&code), code);
        // 随机性：两次生成不同。
        assert_ne!(generate_register_code(), generate_register_code());
    }

    /// ADR-0014 三档矩阵全集：viewer 看、runner 看 + 跑、admin 全量；
    /// 不满足的动作一律 false（档位判定无双判据）。
    #[test]
    fn role_permission_matrix_matches_adr_0014() {
        use Permission::{Manage, Run, View};

        assert!(Role::Viewer.satisfies(View));
        assert!(!Role::Viewer.satisfies(Run));
        assert!(!Role::Viewer.satisfies(Manage));

        assert!(Role::Runner.satisfies(View));
        assert!(Role::Runner.satisfies(Run));
        assert!(!Role::Runner.satisfies(Manage));

        assert!(Role::Admin.satisfies(View));
        assert!(Role::Admin.satisfies(Run));
        assert!(Role::Admin.satisfies(Manage));

        // 档位有序（矩阵的推导基础）：viewer < runner < admin。
        assert!(Role::Viewer < Role::Runner && Role::Runner < Role::Admin);
    }

    #[test]
    fn role_round_trips_storage_text_and_rejects_unknown() {
        for role in [Role::Viewer, Role::Runner, Role::Admin] {
            assert_eq!(Role::parse(role.as_str()).expect("合法取值域"), role);
        }
        let error: StoreError = Role::parse("owner").expect_err("未知角色应视为库损坏");
        assert!(matches!(
            error,
            StoreError::Db(sqlx::Error::ColumnDecode { .. })
        ));
        assert_eq!(Role::Admin.as_str(), "admin");
    }

    /// 假时钟基点（任意值；限流器只做时间差运算）。
    const T0: i64 = 1_700_000_000_000;

    #[test]
    fn limiter_allows_below_threshold_and_blocks_at_fifth_failure() {
        let limiter = LoginRateLimiter::new();
        for i in 1..LOGIN_FAILURE_THRESHOLD {
            limiter.record_login_failure("1.2.3.4", "alice", T0);
            assert!(
                limiter.check_login("1.2.3.4", "alice", T0).is_none(),
                "第 {i} 次失败不应冷却"
            );
        }

        // 第 5 次失败进入冷却：剩余 ≈ 60s。
        limiter.record_login_failure("1.2.3.4", "alice", T0);
        let remaining = limiter
            .check_login("1.2.3.4", "alice", T0)
            .expect("第 5 次失败应冷却");
        assert!(
            (59_000..=60_000).contains(&remaining),
            "首档冷却 60s：{remaining}"
        );

        // 冷却结束（含边界恰好到期）：放行。
        let blocked_until = T0 + LOGIN_COOLDOWN_BASE_MS;
        assert!(
            limiter
                .check_login("1.2.3.4", "alice", blocked_until)
                .is_none()
        );
    }

    #[test]
    fn limiter_cooldown_escalates_and_caps_at_15_minutes() {
        let limiter = LoginRateLimiter::new();
        let mut now = T0;
        // 60s → 120s → 240s → 480s → 900s（960 封顶）→ 900s。
        let expected = [60, 120, 240, 480, 900, 900];
        for (n, &secs) in expected.iter().enumerate() {
            // 攒满阈值进入下一轮冷却；冷却结束后先放行一次再失败，
            // 驱动「冷却中不计、结束后一败即再触发」的真实序列。
            loop {
                limiter.record_login_failure("1.2.3.4", "attacker", now);
                match limiter.check_login("1.2.3.4", "attacker", now) {
                    Some(remaining) => {
                        assert!(
                            (secs * 1000 - 1_000..=secs * 1000).contains(&remaining),
                            "第 {} 次触发冷却应 ≈{secs}s：{remaining}",
                            n + 1
                        );
                        now += remaining; // 跳到冷却结束
                        break;
                    }
                    None => continue,
                }
            }
        }
    }

    #[test]
    fn limiter_success_resets_everything_and_keys_are_independent() {
        let limiter = LoginRateLimiter::new();
        for _ in 0..LOGIN_FAILURE_THRESHOLD {
            limiter.record_login_failure("1.2.3.4", "alice", T0);
        }
        assert!(
            limiter.check_login("1.2.3.4", "alice", T0).is_some(),
            "同 IP 同用户名应冷却"
        );

        // 双键独立：ip 键或 user 键各挡各的面——同 IP 换用户名、同用户名
        // 换 IP 都被拦（对应暴破用户名字典 / 撞库两个攻击面）。
        assert!(
            limiter.check_login("1.2.3.4", "bob", T0).is_some(),
            "同 IP 换用户名：ip 键应拦"
        );
        assert!(
            limiter.check_login("5.6.7.8", "alice", T0).is_some(),
            "同用户名换 IP：user 键应拦"
        );
        assert!(
            limiter.check_login("5.6.7.8", "bob", T0).is_none(),
            "双键都全新：不拦"
        );

        // 成功清零：冷却解除，且失败计数归零（1 次失败不再触发）。
        limiter.record_login_success("1.2.3.4", "alice");
        assert!(limiter.check_login("1.2.3.4", "alice", T0).is_none());
        limiter.record_login_failure("1.2.3.4", "alice", T0);
        assert!(
            limiter.check_login("1.2.3.4", "alice", T0).is_none(),
            "清零后 1 次失败不应冷却"
        );
    }
}
