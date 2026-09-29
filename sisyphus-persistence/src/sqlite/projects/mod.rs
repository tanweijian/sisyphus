//! SQLite project-scoped business repositories.

use crate::database::{StoreError, now_ms};

fn is_unique_violation(error: &sqlx::Error) -> bool {
    error.as_database_error().is_some_and(|db| {
        db.code().as_deref() == Some("2067") || db.message().contains("UNIQUE constraint")
    })
}

pub mod triggers;
