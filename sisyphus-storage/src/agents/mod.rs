//! Transitional Agent row models; business SQL resides in `sisyphus-persistence`.

#[path = "../sqlite/agents/registry.rs"]
pub mod registry;

use crate::database::StoreError;

pub use registry::{AgentVersion, PendingUpgrade};
