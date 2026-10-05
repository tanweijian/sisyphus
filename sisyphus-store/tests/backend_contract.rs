//! Shared backend contract tests.
//!
//! Preserve project, pipeline and build contract coverage while their repositories
//! move through the staged persistence migration.

#[path = "../../tests/support/tempdir.rs"]
mod test_tempdir;

use std::{fmt::Debug, path::Path};

use sisyphus_model::{
    pipeline::{Job, Pipeline, Revision, Shell, Stage, Step},
    validate::BuildSnapshot,
};
use sisyphus_store::{PostgresStore, SqliteStore};

use sisyphus_store::{
    execution::builds::{BuildDataBackend, BuildStatus, StartBuild, TriggerSource},
    postgres::Connection,
    projects::repository::{NewProject, ScmType},
};

trait BusinessBackend {
    type Error: Debug;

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
        data_backend: sisyphus_store::execution::BuildDataBackend::Local,
        snapshot,
    }
}

struct SqliteBackend {
    stores: SqliteStore,
}

impl BusinessBackend for SqliteBackend {
    type Error = sisyphus_store::database::StoreError;

    async fn create_project_and_pipeline(&self, pipeline: &Pipeline) -> Result<i64, Self::Error> {
        let project = self.stores.projects().create(project_input()).await?;
        self.stores
            .pipelines()
            .save("contract-project", "build", pipeline, "owner")
            .await?;
        Ok(project.id)
    }

    async fn missing_project_rejects_pipeline(&self, pipeline: &Pipeline) -> bool {
        self.stores
            .pipelines()
            .save("missing-project", "build", pipeline, "owner")
            .await
            .is_err()
    }

    async fn foreign_key_rejects_orphan_pipeline(&self) -> bool {
        sqlx::query("INSERT INTO pipelines (project_id, name, definition, revision, operator, created_at, updated_at) VALUES (-1, 'orphan', '{}', 1, 'owner', 0, 0)")
            .execute(self.stores.pool())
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
            .builds()
            .start(start_input(project_id, snapshot))
            .await?;
        Ok((build.id, build.number))
    }

    async fn finish_build(&self, build_id: i64) -> Result<bool, Self::Error> {
        self.stores
            .builds()
            .transition(
                build_id,
                BuildStatus::Succeeded,
                sisyphus_storage::database::now_ms(),
            )
            .await
    }

    async fn build_status(&self, build_id: i64) -> Result<BuildStatus, Self::Error> {
        Ok(self
            .stores
            .builds()
            .get(build_id)
            .await?
            .expect("build")
            .status)
    }
}

struct PostgresBackend {
    store: PostgresStore,
}

impl BusinessBackend for PostgresBackend {
    type Error = sisyphus_storage::postgres::PgError;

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
            .execute(self.store.pool())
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
            .transition_build(
                build_id,
                BuildStatus::Succeeded,
                sisyphus_storage::database::now_ms(),
            )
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

fn pg_store_error(
    error: sisyphus_store::database::StoreError,
) -> sisyphus_storage::postgres::PgError {
    sisyphus_storage::postgres::PgError::Query(error.to_string())
}

fn test_data_dir() -> test_tempdir::TempDir {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    std::fs::create_dir_all(&root).expect("test root");
    test_tempdir::tempdir_in(root).expect("data directory")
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

/// Project, pipeline and build behavior shared by both relational backends.
async fn run_business_contract<B: BusinessBackend>(backend: &B) -> i64 {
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_backend_business_contract() {
    let dir = test_data_dir();
    let stores = SqliteStore::open(dir.path()).await.expect("sqlite");
    let project_id = run_business_contract(&SqliteBackend { stores }).await;
    let reopened = SqliteStore::open(dir.path()).await.expect("reopen sqlite");
    assert_eq!(
        reopened
            .builds()
            .get_by_number(project_id, "build", 2)
            .await
            .expect("build lookup")
            .expect("build 2")
            .number,
        2
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_upgrade_pins_legacy_builds_from_existing_metadata() {
    let dir = test_data_dir();
    let stores = SqliteStore::open(dir.path()).await.expect("sqlite");
    let project_id = run_business_contract(&SqliteBackend { stores }).await;
    let reopened = SqliteStore::open(dir.path()).await.expect("reopen sqlite");
    let local_id = reopened
        .builds()
        .get_by_number(project_id, "build", 1)
        .await
        .unwrap()
        .unwrap()
        .id;
    let s3_id = reopened
        .builds()
        .get_by_number(project_id, "build", 2)
        .await
        .unwrap()
        .unwrap()
        .id;
    sqlx::query("UPDATE builds SET data_backend = NULL WHERE id IN (?, ?)")
        .bind(local_id)
        .bind(s3_id)
        .execute(reopened.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO artifacts (build_id, name, path, size, sha256, created_at, retention_until, backend) VALUES (?, 'old.bin', 'old-key', 1, 'hash', 0, 0, 's3')")
        .bind(s3_id)
        .execute(reopened.pool())
        .await
        .unwrap();
    reopened.builds().pin_legacy_data_backends().await.unwrap();
    assert_eq!(
        reopened
            .builds()
            .get(local_id)
            .await
            .unwrap()
            .unwrap()
            .data_backend,
        Some(BuildDataBackend::Local),
    );
    assert_eq!(
        reopened
            .builds()
            .get(s3_id)
            .await
            .unwrap()
            .unwrap()
            .data_backend,
        Some(BuildDataBackend::S3),
    );
    sqlx::query("UPDATE builds SET data_backend = NULL WHERE id = ?")
        .bind(local_id)
        .execute(reopened.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO s3_backend_identity (id, endpoint, region, bucket, prefix, recorded_at) VALUES (1, 'http://s3', 'r', 'b', 'p', 0)")
        .execute(reopened.pool())
        .await
        .unwrap();
    reopened.builds().pin_legacy_data_backends().await.unwrap();
    assert_eq!(
        reopened
            .builds()
            .get(local_id)
            .await
            .unwrap()
            .unwrap()
            .data_backend,
        Some(BuildDataBackend::S3),
    );
}

/// Run the exact same contract against a real PostgreSQL service in CI.
///
/// The test is ignored locally because it needs a disposable database owned by
/// the non-superuser application account.  CI supplies these fields and runs
/// this test for both the oldest and newest supported PostgreSQL majors.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires SISYPHUS_TEST_POSTGRES_* connection fields"]
async fn postgres_backend_business_contract() {
    let dir = test_data_dir();
    let connection = postgres_test_connection();
    let identity = dir.path().join("installation.id");
    std::fs::write(&identity, "contract-installation").expect("local identity");
    let store = PostgresStore::open(&connection, &identity, false)
        .await
        .expect("postgres");
    let project_id = run_business_contract(&PostgresBackend { store }).await;
    let reopened = PostgresStore::open(&connection, &identity, false)
        .await
        .expect("reopen postgres");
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
