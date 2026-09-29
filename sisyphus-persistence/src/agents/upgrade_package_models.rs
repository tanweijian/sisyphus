//! Upgrade package names, targets and metadata owned by persistence.

use super::AgentVersion;
use serde::{Deserialize, Serialize};
use sisyphus_storage::database::StoreError;

/// 包名长度上限（`sisyphus-agent-<ver>-<os>-<arch>.tar.gz|.zip` 宽松界）。
pub const PACKAGE_NAME_MAX: usize = 256;

/// 包名校验：非空、无路径分隔符（`/` `\`）、非 `.`/`..`、无控制字符、
/// 长度 <= [`PACKAGE_NAME_MAX`]——包名直接成为对象 key 与 URL 段，非法名
/// 在这里与 API 层（409/422）双重拒绝。
pub fn validate_package_name(name: &str) -> Result<(), StoreError> {
    let invalid = |what: &str| StoreError::Invalid(format!("升级包名非法（{what}）：{name}"));
    if name.trim().is_empty() {
        return Err(invalid("空名"));
    }
    if name.len() > PACKAGE_NAME_MAX {
        return Err(invalid(&format!("超过 {PACKAGE_NAME_MAX} 字符")));
    }
    if name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err(invalid("不得为路径段"));
    }
    if name.chars().any(char::is_control) {
        return Err(invalid("含控制字符"));
    }
    Ok(())
}

/// 升级包目标 OS（ADR-0010 发布矩阵子集：Linux/macOS/Windows）。落库为小写
/// 文本（`linux`/`macos`/`windows`），serde 同形——`#[serde(rename_all =
/// "lowercase")]` 与 DB TEXT 列往返一致。typed 取代裸 `String`：解析期一次
/// 校验，下游无字符串 typo 风险（Primitive Obsession 收口）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum TargetOs {
    /// Linux。
    Linux,
    /// macOS。
    Macos,
    /// Windows。
    Windows,
}

impl TargetOs {
    /// 落库/查询文本。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Macos => "macos",
            Self::Windows => "windows",
        }
    }

    /// 从落库文本解析（未知值视为库损坏——取值域由解析期保证）。
    pub fn parse(s: &str) -> Result<Self, StoreError> {
        match s {
            "linux" => Ok(Self::Linux),
            "macos" => Ok(Self::Macos),
            "windows" => Ok(Self::Windows),
            other => Err(StoreError::Db(sqlx::Error::ColumnDecode {
                index: "target_os".into(),
                source: format!("未知 target_os：{other}").into(),
            })),
        }
    }
}

impl std::fmt::Display for TargetOs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 升级包目标架构（ADR-0010：x86_64/aarch64）。与 [`TargetOs`] 同纪律。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum TargetArch {
    /// x86_64。
    #[serde(rename = "x86_64")]
    X86_64,
    /// aarch64。
    #[serde(rename = "aarch64")]
    Aarch64,
}

impl TargetArch {
    /// 落库/查询文本。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
        }
    }

    /// 从落库文本解析（未知值视为库损坏）。
    pub fn parse(s: &str) -> Result<Self, StoreError> {
        match s {
            "x86_64" => Ok(Self::X86_64),
            "aarch64" => Ok(Self::Aarch64),
            other => Err(StoreError::Db(sqlx::Error::ColumnDecode {
                index: "target_arch".into(),
                source: format!("未知 target_arch：{other}").into(),
            })),
        }
    }
}

impl std::fmt::Display for TargetArch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 升级包元数据行（`upgrade_packages` 表一行的 Rust 形态）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradePackageMeta {
    /// 包名（ADR-0010 规范 `sisyphus-agent-<ver>-<os>-<arch>`，全局唯一）。
    pub package_name: String,
    /// 解析自文件名的版本（JSON 落库）。
    pub version: AgentVersion,
    /// 目标 OS。
    pub target_os: TargetOs,
    /// 目标架构。
    pub target_arch: TargetArch,
    /// 字节数。
    pub size: u64,
    /// SHA-256 校验和（十六进制小写）。
    pub sha256: String,
    /// 上传时刻（Unix 毫秒）。
    pub created_at: i64,
}
