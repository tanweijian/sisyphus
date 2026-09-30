//! SQLite business persistence modules.

/// Build and Job repositories.
pub mod execution;

/// Project-scoped business repositories.
pub mod projects;

pub(crate) mod adapter;
