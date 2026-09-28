//! 业务迁移和持久化组合入口。

use std::path::Path;

use sisyphus_storage::{
    bundle::StoreBundle,
    database::{SqliteDatabase, StoreError},
    postgres::{Connection, InstanceLock, PgError, PgStore},
};
use sqlx::migrate::Migrator;

/// SQLite 业务迁移集合；迁移文件沿用已发布的版本与内容。
pub static SQLITE_MIGRATIONS: Migrator = sqlx::migrate!("./src/sqlite/migrations");
/// PostgreSQL 业务迁移集合；迁移文件沿用已发布的版本与内容。
pub static POSTGRES_MIGRATIONS: Migrator = sqlx::migrate!("./src/postgres/migrations");

/// SQLite 的首个业务组合入口。其余仓储暂经旧组合根过渡。
pub struct SqlitePersistence {
    stores: StoreBundle,
}

impl SqlitePersistence {
    /// Open the configured SQLite file and apply the business migration set.
    pub async fn open(data_dir: &Path) -> Result<Self, StoreError> {
        let database = SqliteDatabase::open(data_dir, &SQLITE_MIGRATIONS).await?;
        let stores = StoreBundle::from_sqlite_pool(database.into_pool());
        Ok(Self { stores })
    }

    /// Whether this installation still needs its first administrator.
    pub async fn setup_needed(&self) -> Result<bool, StoreError> {
        self.stores.setup.setup_needed().await
    }

    /// Atomically create the first administrator; false means Setup was already claimed.
    pub async fn create_first_admin(
        &self,
        username: &str,
        password_hash: &str,
    ) -> Result<bool, StoreError> {
        Ok(self
            .stores
            .setup
            .create_first_admin(username, password_hash)
            .await?
            .is_some())
    }

    /// Other business paths migrate in later tickets.
    pub fn into_legacy_bundle(self) -> StoreBundle {
        self.stores
    }
}

/// PostgreSQL 的首个业务组合入口。其余仓储暂经旧 store 过渡。
pub struct PostgresPersistence {
    store: PgStore,
}

impl PostgresPersistence {
    /// Connect to the configured PostgreSQL database and apply business migrations.
    pub async fn open(
        connection: &Connection,
        identity_path: &Path,
        completed: bool,
    ) -> Result<Self, PgError> {
        let store =
            PgStore::open(connection, identity_path, completed, &POSTGRES_MIGRATIONS).await?;
        Ok(Self { store })
    }

    /// Whether this installation still needs its first administrator.
    pub async fn setup_needed(&self) -> Result<bool, PgError> {
        self.store.setup_needed().await
    }

    /// Hold the single Server advisory lock for this installation.
    pub async fn acquire_instance_lock(&self) -> Result<InstanceLock, PgError> {
        self.store.acquire_instance_lock().await
    }

    /// Atomically create the first administrator and bind this installation ID.
    pub async fn create_first_admin(
        &self,
        username: &str,
        password_hash: &str,
        installation_id: &str,
    ) -> Result<bool, PgError> {
        self.store
            .create_first_admin(username, password_hash, installation_id)
            .await
    }

    /// Other business paths migrate in later tickets.
    pub fn into_legacy_store(self) -> PgStore {
        self.store
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    trait SetupContract {
        type Error: std::fmt::Debug;
        async fn setup_needed(&self) -> Result<bool, Self::Error>;
        async fn create_first_admin(&self, username: &str, hash: &str)
        -> Result<bool, Self::Error>;
    }

    impl SetupContract for SqlitePersistence {
        type Error = StoreError;

        async fn setup_needed(&self) -> Result<bool, Self::Error> {
            self.setup_needed().await
        }

        async fn create_first_admin(
            &self,
            username: &str,
            hash: &str,
        ) -> Result<bool, Self::Error> {
            self.create_first_admin(username, hash).await
        }
    }

    struct PostgresSetup {
        persistence: PostgresPersistence,
        installation_id: String,
    }

    impl SetupContract for PostgresSetup {
        type Error = PgError;

        async fn setup_needed(&self) -> Result<bool, Self::Error> {
            self.persistence.setup_needed().await
        }

        async fn create_first_admin(
            &self,
            username: &str,
            hash: &str,
        ) -> Result<bool, Self::Error> {
            self.persistence
                .create_first_admin(username, hash, &self.installation_id)
                .await
        }
    }

    async fn assert_setup_contract<T: SetupContract>(setup: &T) {
        assert!(setup.setup_needed().await.expect("initial setup"));
        assert!(
            setup
                .create_first_admin("owner", "stored-hash")
                .await
                .expect("first claim")
        );
        assert!(
            !setup
                .create_first_admin("second", "unused-hash")
                .await
                .expect("second claim")
        );
        assert!(!setup.setup_needed().await.expect("completed setup"));
    }

    #[tokio::test]
    async fn sqlite_setup_claim_survives_reopen() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
        let dir = tempfile::tempdir_in(root).expect("data dir");
        let persistence = crate::SqlitePersistence::open(dir.path())
            .await
            .expect("open");
        assert_setup_contract(&persistence).await;
        drop(persistence);
        let reopened = crate::SqlitePersistence::open(dir.path())
            .await
            .expect("reopen");
        assert!(!reopened.setup_needed().await.expect("completed setup"));
    }

    /// CI supplies a real, isolated PostgreSQL database for this contract.
    #[tokio::test]
    #[ignore = "requires SISYPHUS_TEST_POSTGRES_* connection fields"]
    async fn postgres_setup_claim_survives_reopen() {
        let host = std::env::var("SISYPHUS_TEST_POSTGRES_HOST").expect("host");
        let port = std::env::var("SISYPHUS_TEST_POSTGRES_PORT")
            .expect("port")
            .parse()
            .expect("numeric port");
        let connection = Connection {
            host,
            port,
            database: std::env::var("SISYPHUS_TEST_POSTGRES_DATABASE").expect("database"),
            username: std::env::var("SISYPHUS_TEST_POSTGRES_USERNAME").expect("username"),
            password: std::env::var("SISYPHUS_TEST_POSTGRES_PASSWORD").expect("password"),
            verify_tls: std::env::var("SISYPHUS_TEST_POSTGRES_TLS")
                .is_ok_and(|mode| mode == "verify-full"),
            ca_path: None,
        };
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
        let dir = tempfile::tempdir_in(root).expect("data dir");
        let identity = dir.path().join("installation.id");
        let installation_id = "persistence-setup-contract";
        std::fs::write(&identity, installation_id).expect("local installation identity");
        let setup = PostgresSetup {
            persistence: PostgresPersistence::open(&connection, &identity, false)
                .await
                .expect("open"),
            installation_id: installation_id.into(),
        };
        assert_setup_contract(&setup).await;
        drop(setup);
        let reopened = PostgresPersistence::open(&connection, &identity, true)
            .await
            .expect("reopen");
        assert!(!reopened.setup_needed().await.expect("completed setup"));
    }
}
