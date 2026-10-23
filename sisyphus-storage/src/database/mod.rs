//! Typed database infrastructure and migration capabilities.

pub use crate::sqlite::{BACKUPS_DIR, DB_FILE_NAME, StoreError, bootstrap_with_migrations, now_ms};

use std::path::Path;

use sqlx::{PgPool, Postgres, Sqlite, SqlitePool, Transaction, migrate::Migrator};

use crate::postgres::{Connection, PgError};

/// A connected SQLite database with caller-supplied migrations applied.
#[derive(Debug, Clone)]
pub struct SqliteDatabase {
    pool: SqlitePool,
}

impl SqliteDatabase {
    /// Wrap an already configured SQLite pool.
    pub fn from_pool(pool: SqlitePool) -> Self {
        Self { pool }
    }
    /// Open the selected data directory, backing up an existing database before upgrades.
    pub async fn open(data_dir: &Path, migrations: &Migrator) -> Result<Self, StoreError> {
        Ok(Self {
            pool: bootstrap_with_migrations(data_dir, migrations).await?,
        })
    }

    /// Begin a typed SQLite transaction for a business repository.
    pub async fn begin(&self) -> Result<Transaction<'static, Sqlite>, StoreError> {
        Ok(self.pool.begin().await?)
    }

    /// Borrow the connection pool while composing repositories.
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Transfer the pool to a business repository.
    pub fn into_pool(self) -> SqlitePool {
        self.pool
    }
}

/// A connected PostgreSQL database with typed transaction and migration capability.
#[derive(Debug, Clone)]
pub struct PostgresDatabase {
    pool: PgPool,
}

impl PostgresDatabase {
    /// Connect using already-resolved settings.
    pub async fn connect(connection: &Connection) -> Result<Self, PgError> {
        let pool = crate::postgres::connect(connection).await?;
        Ok(Self { pool })
    }

    /// Apply a caller-owned migration collection.
    pub async fn migrate(&self, migrations: &Migrator) -> Result<(), PgError> {
        migrations
            .run(&self.pool)
            .await
            .map_err(|error| PgError::Migration(error.to_string()))
    }

    /// Begin a typed PostgreSQL transaction for a business repository.
    pub async fn begin(&self) -> Result<Transaction<'static, Postgres>, PgError> {
        self.pool
            .begin()
            .await
            .map_err(|error| PgError::Query(error.to_string()))
    }

    /// Borrow the connection pool while composing repositories.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Transfer the pool to a business repository.
    pub fn into_pool(self) -> PgPool {
        self.pool
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires SISYPHUS_TEST_POSTGRES_* connection fields"]
    async fn postgres_caller_supplied_migrations_and_transaction_rollback() {
        static MIGRATIONS: Migrator = sqlx::migrate!("./tests/fixtures/infrastructure");
        let connection = Connection {
            host: std::env::var("SISYPHUS_TEST_POSTGRES_HOST").expect("host"),
            port: std::env::var("SISYPHUS_TEST_POSTGRES_PORT")
                .expect("port")
                .parse()
                .expect("numeric port"),
            database: std::env::var("SISYPHUS_TEST_POSTGRES_DATABASE").expect("database"),
            username: std::env::var("SISYPHUS_TEST_POSTGRES_USERNAME").expect("username"),
            password: std::env::var("SISYPHUS_TEST_POSTGRES_PASSWORD").expect("password"),
            verify_tls: false,
            ca_path: None,
        };
        PostgresDatabase::probe(&connection)
            .await
            .expect("schema privilege probe");
        let database = PostgresDatabase::connect(&connection)
            .await
            .expect("connect");
        database
            .migrate(&MIGRATIONS)
            .await
            .expect("injected migration");
        let mut tx = database.begin().await.expect("transaction");
        sqlx::query("INSERT INTO infrastructure_probe (id) VALUES (1)")
            .execute(&mut *tx)
            .await
            .expect("insert");
        tx.rollback().await.expect("rollback");
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM infrastructure_probe")
            .fetch_one(database.pool())
            .await
            .expect("count");
        assert_eq!(count, 0);
    }
}
