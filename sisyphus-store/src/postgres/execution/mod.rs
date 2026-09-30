use sqlx::PgPool;

/// PostgreSQL build and job repositories.
#[derive(Debug, Clone)]
pub struct ExecutionStore {
    pub(crate) pool: PgPool,
}

impl ExecutionStore {
    /// Construct an execution repository from a PostgreSQL pool.
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

mod builds;
mod jobs;
