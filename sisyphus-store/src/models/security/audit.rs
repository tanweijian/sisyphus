//! Identity and audit models shared with business repositories.

/// 审计事件类型（ADR-0015 清单 ∩ B2b 面；落库文本 `as_str()` 为契约值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditEvent {
    /// Non-secret instance settings changed; before/after values are recorded.
    InstanceSettingsChanged,
    /// 登录成功。
    LoginSuccess,
    /// 登录失败（用户不存在与密码错误同记——不区分，与 401 响应形态一致）。
    LoginFailure,
    /// 登出（cookie 会话删除；Bearer 面无会话可结束，不记）。
    Logout,
    /// 用户建立（全局 admin 建号 / 自注册 / setup wizard 首个 admin）。
    UserCreated,
    /// 禁用用户（同秒删其全部 session 与 PAT，踢线）。
    UserDisabled,
    /// 启用用户。
    UserEnabled,
    /// 管理员代办重置密码。
    PasswordReset,
    /// 创建 PAT（detail 记令牌名）。
    PatCreated,
    /// 吊销 PAT（detail 记令牌名）。
    PatRevoked,
    /// 创建项目。
    ProjectCreated,
    /// 发起项目异步删除（冻结授权并进入清理队列）。
    ProjectDeletionRequested,
    /// 成员角色变更（整组分配；detail 记落定清单）。
    MemberRolesChanged,
    /// 机密建立（detail 只记名）。
    SecretCreated,
    /// 机密覆写（detail 只记名）。
    SecretOverwritten,
    /// 机密删除（detail 只记名）。
    SecretDeleted,
    /// 建 Agent 条目（ADR-0015 清单：Agent 建立 + 注册码签发；detail 记
    /// 构建机名——token/注册码值永不落审计）。
    AgentCreated,
    /// 停用 Agent（即吊销 token 踢线；detail 记构建机名）。
    AgentDisabled,
    /// 启用 Agent（撤销停用；detail 记构建机名）。
    AgentEnabled,
    /// 注册码兑 token（票 #57：Agent 凭一次性注册码换长期 token——token
    /// 换新并吊销旧值；actor 记 Agent 名，detail 记构建机名，注册码/token
    /// 值永不落审计）。
    AgentRegistered,
    /// 设置/清空项目 SCM 凭据（B5-T3，ADR-0015：凭据变更属安全事件；detail
    /// 只记 set/clear 动作，永不记用户名/密码值——值形态在审计路径不存在）。
    ScmCredentialSet,
    /// 上传升级包（B5-T4，ADR-0017：管理员上传 agent 发行包；detail 记包名 +
    /// 解析版本 + 目标三元组，sha256 不落审计——下载端点另校验）。
    UpgradePackageUploaded,
    /// 删除升级包（B5-T4，ADR-0017：管理员删旧包；detail 记包名）。
    UpgradePackageDeleted,
    /// 下发升级指令（B5-T4，ADR-0017：全量/单台；detail 记包名 + 目标 Agent
    /// 名清单——指令值/下载 URL 不落审计）。
    UpgradeCommandIssued,
    /// 全局 SMTP 配置变更（B5-T5，ADR-0015：全局配置变更是审计事件；detail 记
    /// 非机密配置字段 + password_changed 布尔——密码值永不落审计，值形态在
    /// 审计路径不存在）。全局资源、全局 admin 档（ADR-0014）。
    SmtpConfigChanged,
    /// 管理员确认未归档日志永久丢失。
    LogArchiveLost,
}

impl AuditEvent {
    /// 全部事件类型（契约单点：`as_str` 映射 + [`Self::parse`] 识别 +
    /// OpenAPI enum 生成的共同来源——新增事件类型只改这里与 [`Self::as_str`]）。
    pub const ALL: [AuditEvent; 26] = [
        Self::InstanceSettingsChanged,
        Self::LogArchiveLost,
        Self::LoginSuccess,
        Self::LoginFailure,
        Self::Logout,
        Self::UserCreated,
        Self::UserDisabled,
        Self::UserEnabled,
        Self::PasswordReset,
        Self::PatCreated,
        Self::PatRevoked,
        Self::ProjectCreated,
        Self::ProjectDeletionRequested,
        Self::MemberRolesChanged,
        Self::SecretCreated,
        Self::SecretOverwritten,
        Self::SecretDeleted,
        Self::AgentCreated,
        Self::AgentDisabled,
        Self::AgentEnabled,
        Self::AgentRegistered,
        Self::ScmCredentialSet,
        Self::UpgradePackageUploaded,
        Self::UpgradePackageDeleted,
        Self::UpgradeCommandIssued,
        Self::SmtpConfigChanged,
    ];

    /// 落库 / 查询过滤文本（契约值；filter 参数按此匹配）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InstanceSettingsChanged => "instance_settings_changed",
            Self::LogArchiveLost => "log_archive_lost",
            Self::LoginSuccess => "login_success",
            Self::LoginFailure => "login_failure",
            Self::Logout => "logout",
            Self::UserCreated => "user_created",
            Self::UserDisabled => "user_disabled",
            Self::UserEnabled => "user_enabled",
            Self::PasswordReset => "password_reset",
            Self::PatCreated => "pat_created",
            Self::PatRevoked => "pat_revoked",
            Self::ProjectCreated => "project_created",
            Self::ProjectDeletionRequested => "project_deletion_requested",
            Self::MemberRolesChanged => "member_roles_changed",
            Self::SecretCreated => "secret_created",
            Self::SecretOverwritten => "secret_overwritten",
            Self::SecretDeleted => "secret_deleted",
            Self::AgentCreated => "agent_created",
            Self::AgentDisabled => "agent_disabled",
            Self::AgentEnabled => "agent_enabled",
            Self::AgentRegistered => "agent_registered",
            Self::ScmCredentialSet => "scm_credential_set",
            Self::UpgradePackageUploaded => "upgrade_package_uploaded",
            Self::UpgradePackageDeleted => "upgrade_package_deleted",
            Self::UpgradeCommandIssued => "upgrade_command_issued",
            Self::SmtpConfigChanged => "smtp_config_changed",
        }
    }

    /// 从契约文本解析（审计端点的 `event` 过滤参数校验用）；未知值
    /// `None`（调用侧 422，不落任何查询）。
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.as_str() == s)
    }
}

/// 审计行（repo 查询返回；`detail` 为 JSON 文本，API 层解析）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEntry {
    /// 行 id。
    pub id: i64,
    /// 事件时间（Unix 毫秒）。
    pub ts: i64,
    /// 操作人（用户名）。
    pub actor: String,
    /// 事件类型（[`AuditEvent::as_str`] 契约值）。
    pub event: String,
    /// 项目名（可空：非项目域事件）。
    pub project_name: Option<String>,
    /// JSON 文本（可空：机密名 / 目标用户 / 成员清单等）。
    pub detail: Option<String>,
}

/// 查询过滤条件（全部可选：仅提供者参与过滤，AND 组合）。
#[derive(Debug, Clone, Default)]
pub struct AuditQuery {
    /// 时间下限（含，Unix 毫秒）。
    pub since: Option<i64>,
    /// 时间上限（含，Unix 毫秒）。
    pub until: Option<i64>,
    /// 操作人精确匹配。
    pub user: Option<String>,
    /// 项目名精确匹配。
    pub project: Option<String>,
    /// 事件类型（[`AuditEvent::as_str`] 契约值）。
    pub event: Option<String>,
}
