//! 项目及其流水线、成员、触发器和凭据。

#[path = "../sqlite/projects/favorites.rs"]
pub mod favorites;
#[path = "../sqlite/projects/members.rs"]
pub mod members;
#[path = "../sqlite/projects/pipelines.rs"]
pub mod pipelines;
#[path = "../sqlite/projects/repository.rs"]
pub mod repository;
#[path = "../sqlite/projects/scm_credentials.rs"]
pub mod scm_credentials;
#[path = "../sqlite/projects/secrets.rs"]
pub mod secrets;
#[path = "../sqlite/projects/triggers.rs"]
pub mod triggers;

use crate::database::{StoreError, is_busy, is_unique_violation, now_ms};

pub use scm_credentials::ScmCredentialRepo;
