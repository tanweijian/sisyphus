//! SQLite build and job repositories with business SQL and row mappings.

use sisyphus_storage::database::{StoreError, now_ms};

fn is_unique_violation(error: &sqlx::Error) -> bool {
    error.as_database_error().is_some_and(|db| {
        db.code().as_deref() == Some("2067") || db.message().contains("UNIQUE constraint")
    })
}

fn is_busy(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(|db| matches!(db.code().as_deref(), Some("5") | Some("517")))
}

pub mod builds;
pub mod jobs;
