//! SQLite project and Pipeline business repositories.
/// Per-user Pipeline favorites.
pub mod favorites;
/// Project membership and roles.
pub mod members;
/// Pipeline definitions and revisions.
pub mod pipelines;
/// Project metadata.
pub mod repository;
/// Opaque SCM credentials.
pub mod scm_credentials;
/// Opaque project secrets.
pub mod secrets;

pub use crate::database::{StoreError, now_ms};

fn is_unique_violation(err: &sqlx::Error) -> bool {
    err.as_database_error().is_some_and(|db| {
        db.code().as_deref() == Some("2067") || db.message().contains("UNIQUE constraint")
    })
}

fn is_busy(err: &sqlx::Error) -> bool {
    err.as_database_error()
        .is_some_and(|db| matches!(db.code().as_deref(), Some("5") | Some("517")))
}

/// Cron and SCM poll triggers.
pub use crate::sqlite::projects::triggers;
