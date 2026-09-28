//! Agent 注册状态与升级包持久化。

#[path = "../sqlite/agents/registry.rs"]
pub mod registry;
#[path = "../sqlite/agents/upgrade_packages.rs"]
pub mod upgrade_packages;

use crate::database::{StoreError, is_unique_violation, now_ms};

pub use registry::{AgentVersion, PendingUpgrade};
pub use upgrade_packages::{
    LocalDiskUpgradePackageStore, PACKAGE_NAME_MAX, UpgradePackageBytes, UpgradePackageMeta,
    UpgradePackageRepo, validate_package_name,
};
