//! Build and Job business persistence.
//!
//! SQLite and PostgreSQL implementations retain dialect-specific SQL and locking
//! behind the same persisted row and state contracts.

pub use crate::sqlite::execution::builds;
pub use crate::sqlite::execution::jobs;

pub use builds::{
    BuildDataBackend, BuildRepo, BuildRow, BuildStatus, BuildTransition, StartBuild, TriggerSource,
};
pub use jobs::{DependencyState, JobRepo, JobRow, JobStatus, NewJob};

use crate::database::StoreError;
use crate::postgres_execution;
use sqlx::PgPool;
use std::ops::Deref;

/// PostgreSQL execution repositories use the same business row and state
/// types as SQLite while retaining their dialect-specific SQL and locks.
#[derive(Debug, Clone)]
pub struct PostgresExecutionStore {
    inner: postgres_execution::ExecutionStore,
}

impl PostgresExecutionStore {
    /// Construct from the installation's PostgreSQL pool.
    pub fn new(pool: PgPool) -> Self {
        Self {
            inner: postgres_execution::ExecutionStore::new(pool),
        }
    }

    /// SQLite-shaped alias for starting a build.
    pub async fn start(&self, input: StartBuild) -> Result<BuildRow, StoreError> {
        self.inner.start_build(input).await
    }

    /// SQLite-shaped alias for reading a build.
    pub async fn get(&self, id: i64) -> Result<Option<BuildRow>, StoreError> {
        self.inner.build(id).await
    }

    /// SQLite-shaped alias for FIFO promotion.
    pub async fn promote_oldest_if_idle(
        &self,
        project_id: i64,
        pipeline: &str,
        at: i64,
    ) -> Result<Option<BuildRow>, StoreError> {
        self.inner
            .promote_oldest_build(project_id, pipeline, at)
            .await
    }

    /// SQLite-shaped alias for conditional state transition.
    pub async fn transition(
        &self,
        id: i64,
        to: BuildStatus,
        at: i64,
    ) -> Result<BuildTransition, StoreError> {
        self.inner.transition_build(id, to, at).await
    }

    /// SQLite-shaped alias for same-number reruns.
    pub async fn rerun_from_failed(&self, id: i64) -> Result<Option<BuildRow>, StoreError> {
        self.inner.rerun_build_from_failed(id).await
    }

    /// SQLite-shaped alias for transactional fail-fast cascade.
    pub async fn fail_fast_cascade(
        &self,
        id: i64,
        stage: i32,
        at: i64,
    ) -> Result<Option<i64>, StoreError> {
        self.inner.fail_fast_build(id, stage, at).await
    }
}

impl Deref for PostgresExecutionStore {
    type Target = postgres_execution::ExecutionStore;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}
