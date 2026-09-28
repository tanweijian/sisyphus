//! Shared backend contract tests.
//!
//! Every relational backend must preserve the same externally visible setup
//! invariants: setup starts open, exactly one concurrent first-admin claim wins,
//! the losing claim has no side effects, and the initialized marker survives a
//! reopen.  Keeping the assertions in one generic function prevents the SQLite
//! and PostgreSQL tests from drifting into two different specifications.

use std::{fmt::Debug, path::Path};

use sisyphus_model::{
    pipeline::{Job, Pipeline, Revision, Shell, Stage, Step},
    validate::BuildSnapshot,
};

use crate::{
    bundle::StoreBundle,
    execution::builds::{BuildStatus, StartBuild, TriggerSource},
    postgres::{Connection, PgStore},
    projects::repository::{NewProject, ScmType},
};

trait SetupBackend {
    type Error: Debug;

    async fn setup_needed(&self) -> Result<bool, Self::Error>;
    async fn seed_claim_conflict(&self) -> Result<(), Self::Error>;
    async fn claim_first_admin(&self, username: &str) -> Result<bool, Self::Error>;
    async fn duplicate_user_is_rejected(&self) -> Result<bool, Self::Error>;
    async fn create_project_and_pipeline(&self, pipeline: &Pipeline) -> Result<i64, Self::Error>;
    async fn missing_project_rejects_pipeline(&self, pipeline: &Pipeline) -> bool;
    async fn foreign_key_rejects_orphan_pipeline(&self) -> bool;
    async fn start_build(
        &self,
        project_id: i64,
        snapshot: BuildSnapshot,
    ) -> Result<(i64, i64), Self::Error>;
    async fn finish_build(&self, build_id: i64) -> Result<bool, Self::Error>;
    async fn build_status(&self, build_id: i64) -> Result<BuildStatus, Self::Error>;
}

fn project_input() -> NewProject {
    NewProject {
        name: "contract-project".into(),
        scm_type: ScmType::None,
        scm_url: String::new(),
        default_branch: None,
    }
}

fn pipeline() -> Pipeline {
    Pipeline {
        name: "build".into(),
        parameters: vec![],
        env: vec![],
        notification: None,
        stages: vec![Stage {
            name: "compile".into(),
            when: None,
            jobs: vec![Job {
                name: "compile".into(),
                exec_env: None,
                labels: vec![],
                when: None,
                env: vec![],
                allow_failure: false,
                retry_count: 0,
                timeout_minutes: 0,
                artifact_uploads: vec![],
                artifact_downloads: vec![],
                caches: vec![],
                secrets: vec![],
                steps: vec![Step::Shell {
                    command: "echo contract".into(),
                    shell: Some(Shell::Bash),
                    when: None,
                }],
            }],
        }],
        revision: None,
    }
}

fn start_input(project_id: i64, snapshot: BuildSnapshot) -> StartBuild {
    StartBuild {
        project_id,
        pipeline_name: "build".into(),
        trigger: TriggerSource::Manual,
        trigger_detail: "{}".into(),
        snapshot,
    }
}

struct SqliteBackend {
    stores: StoreBundle,
}

impl SetupBackend for SqliteBackend {
    type Error = crate::database::StoreError;

    async fn setup_needed(&self) -> Result<bool, Self::Error> {
        self.stores.setup.setup_needed().await
    }

    async fn seed_claim_conflict(&self) -> Result<(), Self::Error> {
        self.stores
            .users
            .create("contract-conflict", "existing-hash", false)
            .await?;
        Ok(())
    }

    async fn claim_first_admin(&self, username: &str) -> Result<bool, Self::Error> {
        self.stores
            .setup
            .create_first_admin(username, "contract-hash")
            .await
            .map(|user| user.is_some())
    }

    async fn duplicate_user_is_rejected(&self) -> Result<bool, Self::Error> {
        self.stores
            .users
            .create("contract-user", "contract-hash", false)
            .await?;
        Ok(self
            .stores
            .users
            .create("contract-user", "contract-hash", false)
            .await
            .is_err())
    }

    async fn create_project_and_pipeline(&self, pipeline: &Pipeline) -> Result<i64, Self::Error> {
        let project = self.stores.projects.create(project_input()).await?;
        self.stores
            .pipelines
            .save("contract-project", "build", pipeline, "owner")
            .await?;
        Ok(project.id)
    }

    async fn missing_project_rejects_pipeline(&self, pipeline: &Pipeline) -> bool {
        self.stores
            .pipelines
            .save("missing-project", "build", pipeline, "owner")
            .await
            .is_err()
    }

    async fn foreign_key_rejects_orphan_pipeline(&self) -> bool {
        sqlx::query("INSERT INTO pipelines (project_id, name, definition, revision, operator, created_at, updated_at) VALUES (-1, 'orphan', '{}', 1, 'owner', 0, 0)")
            .execute(self.stores.sqlite_pool_compat())
            .await
            .is_err()
    }

    async fn start_build(
        &self,
        project_id: i64,
        snapshot: BuildSnapshot,
    ) -> Result<(i64, i64), Self::Error> {
        let build = self
            .stores
            .builds
            .start(start_input(project_id, snapshot))
            .await?;
        Ok((build.id, build.number))
    }

    async fn finish_build(&self, build_id: i64) -> Result<bool, Self::Error> {
        self.stores
            .builds
            .transition(build_id, BuildStatus::Succeeded, crate::database::now_ms())
            .await
    }

    async fn build_status(&self, build_id: i64) -> Result<BuildStatus, Self::Error> {
        Ok(self
            .stores
            .builds
            .get(build_id)
            .await?
            .expect("build")
            .status)
    }
}

struct PostgresBackend {
    store: PgStore,
    installation_id: String,
}

impl SetupBackend for PostgresBackend {
    type Error = crate::postgres::PgError;

    async fn setup_needed(&self) -> Result<bool, Self::Error> {
        self.store.setup_needed().await
    }

    async fn seed_claim_conflict(&self) -> Result<(), Self::Error> {
        self.store
            .management()
            .create_user("contract-conflict", "existing-hash", false)
            .await
            .map_err(pg_store_error)?;
        Ok(())
    }

    async fn claim_first_admin(&self, username: &str) -> Result<bool, Self::Error> {
        self.store
            .create_first_admin(username, "contract-hash", &self.installation_id)
            .await
    }

    async fn duplicate_user_is_rejected(&self) -> Result<bool, Self::Error> {
        self.store
            .management()
            .create_user("contract-user", "contract-hash", false)
            .await
            .map_err(|error| crate::postgres::PgError::Query(error.to_string()))?;
        Ok(self
            .store
            .management()
            .create_user("contract-user", "contract-hash", false)
            .await
            .is_err())
    }

    async fn create_project_and_pipeline(&self, pipeline: &Pipeline) -> Result<i64, Self::Error> {
        let management = self.store.management();
        let project = management
            .create_project(project_input())
            .await
            .map_err(pg_store_error)?;
        management
            .save_pipeline("contract-project", "build", pipeline, "owner")
            .await
            .map_err(pg_store_error)?;
        Ok(project.id)
    }

    async fn missing_project_rejects_pipeline(&self, pipeline: &Pipeline) -> bool {
        self.store
            .management()
            .save_pipeline("missing-project", "build", pipeline, "owner")
            .await
            .is_err()
    }

    async fn foreign_key_rejects_orphan_pipeline(&self) -> bool {
        sqlx::query("INSERT INTO pipelines (project_id, name, definition, revision, operator, created_at, updated_at) VALUES (-1, 'orphan', '{}', 1, 'owner', 0, 0)")
            .execute(self.store.pool_for_maintenance())
            .await
            .is_err()
    }

    async fn start_build(
        &self,
        project_id: i64,
        snapshot: BuildSnapshot,
    ) -> Result<(i64, i64), Self::Error> {
        let build = self
            .store
            .execution()
            .start_build(start_input(project_id, snapshot))
            .await
            .map_err(pg_store_error)?;
        Ok((build.id, build.number))
    }

    async fn finish_build(&self, build_id: i64) -> Result<bool, Self::Error> {
        Ok(self
            .store
            .execution()
            .transition_build(build_id, BuildStatus::Succeeded, crate::database::now_ms())
            .await
            .map_err(pg_store_error)?
            .changed)
    }

    async fn build_status(&self, build_id: i64) -> Result<BuildStatus, Self::Error> {
        Ok(self
            .store
            .execution()
            .build(build_id)
            .await
            .map_err(pg_store_error)?
            .expect("build")
            .status)
    }
}

fn pg_store_error(error: crate::database::StoreError) -> crate::postgres::PgError {
    crate::postgres::PgError::Query(error.to_string())
}

fn test_data_dir() -> tempfile::TempDir {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../.test-temp");
    std::fs::create_dir_all(&root).expect("test root");
    tempfile::tempdir_in(root).expect("data directory")
}

fn postgres_test_connection() -> Connection {
    let read = |name: &str| {
        std::env::var(format!("SISYPHUS_TEST_POSTGRES_{name}"))
            .expect("test PostgreSQL configuration")
    };
    Connection {
        host: read("HOST"),
        port: read("PORT").parse().expect("port"),
        database: read("DATABASE"),
        username: read("USERNAME"),
        password: read("PASSWORD"),
        verify_tls: read("TLS") != "disable",
        ca_path: std::env::var("SISYPHUS_TEST_POSTGRES_CA_PATH")
            .ok()
            .map(Into::into),
    }
}

/// The single assertion body executed by every backend implementation.
async fn run_setup_contract<B: SetupBackend>(backend: &B) -> i64 {
    assert!(backend.setup_needed().await.expect("setup state"));
    backend.seed_claim_conflict().await.expect("existing user");
    assert!(
        backend
            .claim_first_admin("contract-conflict")
            .await
            .is_err(),
        "a failed administrator insert must abort the Setup transaction"
    );
    assert!(
        backend
            .setup_needed()
            .await
            .expect("rolled back setup state")
    );

    let (left, right) = tokio::join!(
        backend.claim_first_admin("contract-owner-a"),
        backend.claim_first_admin("contract-owner-b"),
    );
    let claims = [
        left.expect("first concurrent claim"),
        right.expect("second concurrent claim"),
    ];
    assert_eq!(claims.iter().filter(|claimed| **claimed).count(), 1);
    assert!(!backend.setup_needed().await.expect("initialized state"));

    assert!(
        backend
            .duplicate_user_is_rejected()
            .await
            .expect("unique username contract")
    );

    // The conditional marker makes a later request a no-op, rather than a
    // second administrator or a partial transaction.
    assert!(
        !backend
            .claim_first_admin("contract-owner-late")
            .await
            .expect("late claim")
    );

    let pipeline = pipeline();
    assert!(backend.missing_project_rejects_pipeline(&pipeline).await);
    assert!(backend.foreign_key_rejects_orphan_pipeline().await);
    let project_id = backend
        .create_project_and_pipeline(&pipeline)
        .await
        .expect("project and pipeline");
    let snapshot = BuildSnapshot::new(
        pipeline,
        Revision {
            number: 1,
            operator: "owner".into(),
            at_ms: 0,
        },
    );
    let (left, right) = tokio::join!(
        backend.start_build(project_id, snapshot.clone()),
        backend.start_build(project_id, snapshot),
    );
    let (left_id, left_number) = left.expect("first build");
    let (right_id, right_number) = right.expect("second build");
    let mut numbers = [left_number, right_number];
    numbers.sort_unstable();
    assert_eq!(numbers, [1, 2], "concurrent build numbers");
    assert!(
        backend
            .finish_build(left_id)
            .await
            .expect("terminal transition")
    );
    assert!(
        !backend
            .finish_build(left_id)
            .await
            .expect("terminal is absorbing")
    );
    assert_eq!(
        backend.build_status(left_id).await.expect("status"),
        BuildStatus::Succeeded
    );
    assert_eq!(
        backend.build_status(right_id).await.expect("status"),
        BuildStatus::Queued
    );
    project_id
}

#[tokio::test]
async fn sqlite_backend_setup_contract() {
    let dir = test_data_dir();
    let stores = StoreBundle::open_sqlite(dir.path()).await.expect("sqlite");
    let project_id = run_setup_contract(&SqliteBackend { stores }).await;
    let reopened = StoreBundle::open_sqlite(dir.path())
        .await
        .expect("reopen sqlite");
    assert!(
        !reopened
            .setup
            .setup_needed()
            .await
            .expect("persistent setup")
    );
    assert_eq!(
        reopened
            .builds
            .get_by_number(project_id, "build", 2)
            .await
            .expect("build lookup")
            .expect("build 2")
            .number,
        2
    );
}

/// Run the exact same contract against a real PostgreSQL service in CI.
///
/// The test is ignored locally because it needs a disposable database owned by
/// the non-superuser application account.  CI supplies these fields and runs
/// this test for both the oldest and newest supported PostgreSQL majors.
#[tokio::test]
#[ignore = "requires SISYPHUS_TEST_POSTGRES_* connection fields"]
async fn postgres_backend_setup_contract() {
    let dir = test_data_dir();
    let connection = postgres_test_connection();
    let identity = dir.path().join("installation.id");
    std::fs::write(&identity, "contract-installation").expect("local identity");
    let store = PgStore::open(
        &connection,
        &identity,
        false,
        crate::test_support::postgres_migrations(),
    )
    .await
    .expect("postgres");
    let project_id = run_setup_contract(&PostgresBackend {
        store,
        installation_id: "contract-installation".into(),
    })
    .await;
    let reopened = PgStore::open(
        &connection,
        &identity,
        true,
        crate::test_support::postgres_migrations(),
    )
    .await
    .expect("reopen postgres");
    assert!(!reopened.setup_needed().await.expect("persistent setup"));
    assert_eq!(
        reopened
            .execution()
            .build_by_number(project_id, "build", 2)
            .await
            .expect("build lookup")
            .expect("build 2")
            .number,
        2
    );
}

/// A database left at the first supported PostgreSQL schema migrates forward
/// without losing its existing users. The actual migrations, rather than a
/// hand-written approximation of the old schema, seed the fixture.
#[tokio::test]
#[ignore = "requires SISYPHUS_TEST_POSTGRES_* connection fields"]
async fn postgres_prior_schema_upgrades_without_losing_users() {
    use sqlx::{
        PgPool,
        migrate::Migrator,
        postgres::{PgConnectOptions, PgSslMode},
    };

    let dir = test_data_dir();
    let connection = postgres_test_connection();
    let options = PgConnectOptions::new()
        .host(&connection.host)
        .port(connection.port)
        .database(&connection.database)
        .username(&connection.username)
        .password(&connection.password)
        .ssl_mode(if connection.verify_tls {
            PgSslMode::VerifyFull
        } else {
            PgSslMode::Disable
        });
    let pool = PgPool::connect_with(options)
        .await
        .expect("connect old schema");
    let migrations = crate::test_support::postgres_migrations();
    Migrator::with_migrations(vec![migrations.migrations[0].clone()])
        .run(&pool)
        .await
        .expect("first schema");
    sqlx::query("INSERT INTO users (username, password_hash, is_admin, created_at, updated_at) VALUES ('legacy-owner', 'legacy-hash', TRUE, 1, 1)")
        .execute(&pool).await.expect("legacy user");
    pool.close().await;

    let store = PgStore::open(
        &connection,
        &dir.path().join("installation.id"),
        false,
        crate::test_support::postgres_migrations(),
    )
    .await
    .expect("forward migration");
    let user = store
        .user_by_name("legacy-owner")
        .await
        .expect("user lookup")
        .expect("preserved user");
    assert_eq!(user.password_hash, "legacy-hash");
    assert!(
        store
            .management()
            .list_projects(true, user.id, false)
            .await
            .expect("new schema works")
            .is_empty()
    );
}
