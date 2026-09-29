//! PostgreSQL build and job execution repositories.
//! Agent registration and upgrade metadata live in sisyphus-persistence.

use sqlx::PgPool;

mod builds;
mod jobs;

/// Build and job repositories sharing one PostgreSQL pool.
#[derive(Debug, Clone)]
pub struct ExecutionStore {
    pool: PgPool,
}

impl ExecutionStore {
    /// Reuse the installation's PostgreSQL connection pool.
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}
