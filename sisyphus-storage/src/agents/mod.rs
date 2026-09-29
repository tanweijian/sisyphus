//! Agent 行模型与升级包本地字节存储；业务 SQL 位于 `sisyphus-persistence`。

#[path = "../sqlite/agents/registry.rs"]
pub mod registry;
#[path = "../sqlite/agents/upgrade_packages.rs"]
pub mod upgrade_packages;

use crate::database::StoreError;

pub use registry::{AgentVersion, PendingUpgrade};
pub use upgrade_packages::{
    LocalDiskUpgradePackageStore, PACKAGE_NAME_MAX, UpgradePackageBytes, UpgradePackageMeta,
    validate_package_name,
};
