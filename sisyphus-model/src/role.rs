//! 项目成员角色的持久化取值。

/// 项目成员三档角色，按权限由低到高排序。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    /// 只读。
    Viewer,
    /// 可触发和管理构建。
    Runner,
    /// 可管理项目。
    Admin,
}

impl Role {
    /// 落库及 API 使用的稳定文本。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Runner => "runner",
            Self::Admin => "admin",
        }
    }

    /// 解析落库文本；未知值表示数据不符合 schema。
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "viewer" => Ok(Self::Viewer),
            "runner" => Ok(Self::Runner),
            "admin" => Ok(Self::Admin),
            other => Err(format!("未知角色：{other}")),
        }
    }

    /// 此角色是否允许该项目动作。
    pub fn satisfies(self, permission: Permission) -> bool {
        self >= permission.min_role()
    }
}

/// 项目授权动作档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Permission {
    /// 查看项目及其数据。
    View,
    /// 触发、取消及重跑构建。
    Run,
    /// 管理项目及其成员和配置。
    Manage,
}

impl Permission {
    /// 允许此动作的最低项目角色。
    pub fn min_role(self) -> Role {
        match self {
            Self::View => Role::Viewer,
            Self::Run => Role::Runner,
            Self::Manage => Role::Admin,
        }
    }
}
