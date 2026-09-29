//! User, session, PAT, Setup and audit business repositories.

#[path = "security/sqlite_audit.rs"]
pub mod audit;
#[path = "security/log_archive.rs"]
pub mod log_archive;
#[path = "security/postgres_auth.rs"]
pub mod postgres_auth;
#[path = "security/postgres_identity.rs"]
pub mod postgres_identity;
#[path = "security/sqlite_sessions.rs"]
pub mod sessions;
#[path = "security/sqlite_tokens.rs"]
pub mod tokens;
#[path = "security/sqlite_users.rs"]
pub mod users;

pub(crate) use sisyphus_storage::database::{StoreError, now_ms};

fn is_unique_violation(error: &sqlx::Error) -> bool {
    error.as_database_error().is_some_and(|db| {
        db.code().as_deref() == Some("2067") || db.message().contains("UNIQUE constraint")
    })
}
