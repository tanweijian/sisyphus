//! Protocol conversion stays at the Server transport boundary.
use sisyphus_persistence::agents::{AgentVersion, PendingUpgrade};
use sisyphus_proto::agent::{UpgradeCommand, Version};

pub(crate) fn agent_version(version: &Version) -> AgentVersion {
    AgentVersion {
        major: version.major,
        minor: version.minor,
        patch: version.patch,
    }
}

pub(crate) fn upgrade_command(pending: &PendingUpgrade) -> UpgradeCommand {
    UpgradeCommand {
        package_name: pending.package_name.clone(),
        sha256: pending.sha256.clone(),
        download_url: pending.download_url.clone(),
    }
}
