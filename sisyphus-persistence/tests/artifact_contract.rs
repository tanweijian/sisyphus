//! The same artifact publication contract on real SQLite and PostgreSQL schemas.

use futures::{StreamExt, stream};
use sisyphus_persistence::artifacts::publication::{
    ArtifactDownload, ArtifactPublication, PublicationRepository, UploadTarget, download,
};
use sisyphus_persistence::artifacts::{ArtifactBackend, ArtifactState, LocalDiskArtifactStore};
use sisyphus_persistence::artifacts::{postgres as pg_models, repository as sqlite_models};
use sisyphus_persistence::object_store::{S3BackendIdentity, S3Client, S3Config};
use sisyphus_persistence::postgres_objects::PostgresObjects;
use sisyphus_persistence::{
    POSTGRES_MIGRATIONS, PostgresPersistence, SQLITE_MIGRATIONS, SqlitePersistence,
};
use sisyphus_storage::database::StoreError;
use sisyphus_storage::{
    database::{PostgresDatabase, SqliteDatabase},
    object_store::{LocalObjectStore, ObjectStore},
    postgres::Connection,
};
use sqlx::migrate::Migrator;

trait ArtifactContract: PublicationRepository {
    async fn manifest(&self) -> (i64, String);
    async fn publish_manifest(&self, id: i64) -> Result<(), StoreError>;
    async fn manifest_ready(&self, id: i64) -> bool;
}

macro_rules! artifact_contract {
    ($model:ident) => {
        impl ArtifactContract for $model::ArtifactMetadataRepo {
            async fn manifest(&self) -> (i64, String) {
                let (set, entries) = self
                    .create_set(
                        7,
                        11,
                        1,
                        "dist",
                        &[$model::ArtifactSetEntry {
                            path: "binary.bin".into(),
                            kind: $model::ArtifactEntryKind::File,
                            size: 3,
                            sha256: ABC_SHA.into(),
                            executable: false,
                            artifact_name: None,
                        }],
                    )
                    .await
                    .unwrap();
                (set.id, entries[0].artifact_name.clone().unwrap())
            }
            async fn publish_manifest(&self, id: i64) -> Result<(), StoreError> {
                self.publish_set(id).await
            }
            async fn manifest_ready(&self, id: i64) -> bool {
                self.set(id).await.unwrap().unwrap().state == $model::ArtifactSetState::Ready
            }
        }
    };
}
artifact_contract!(sqlite_models);
artifact_contract!(pg_models);

const ABC_SHA: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn data_dir() -> tempfile::TempDir {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/.test-temp");
    std::fs::create_dir_all(&root).unwrap();
    tempfile::tempdir_in(root).unwrap()
}

fn s3_config() -> S3Config {
    S3Config {
        endpoint: "http://127.0.0.1:9000".into(),
        region: "test-region".into(),
        bucket: "historical".into(),
        prefix: "prod".into(),
        access_key_id: "test-access".into(),
        secret_access_key: "test-secret".into(),
        path_style: true,
        ca_path: None,
    }
}

async fn assert_artifact_contract<R, F, Fut>(repo: &R, dir: &std::path::Path, lifetime: F)
where
    R: ArtifactContract,
    F: Fn(bool) -> Fut,
    Fut: std::future::Future<Output = (i64, i64)>,
{
    let local = LocalDiskArtifactStore::new(dir.join("artifacts"));
    let legacy = repo.find(7, "legacy.bin").await.unwrap().unwrap();
    assert_eq!(legacy.path, "7/legacy.bin");
    assert_eq!(legacy.backend, ArtifactBackend::Local);
    assert_eq!(legacy.state, ArtifactState::Ready);
    assert_eq!(legacy.job_id, None);
    assert_eq!(legacy.attempt, None);
    let ArtifactDownload::Local(mut body) = download(&local, None, &legacy, 300).await.unwrap()
    else {
        panic!("legacy local body")
    };
    let mut bytes = Vec::new();
    while let Some(chunk) = body.next().await {
        bytes.extend(chunk.unwrap());
    }
    assert_eq!(bytes, b"abc");

    let target = UploadTarget {
        build_id: 7,
        job_id: 11,
        attempt: 1,
        name: "new.bin",
    };
    let publication = ArtifactPublication::new(repo);
    let (set_id, private_name) = repo.manifest().await;
    assert!(!repo.manifest_ready(set_id).await);
    assert!(
        repo.publish_manifest(set_id).await.is_err(),
        "pending files cannot publish a manifest"
    );
    let file = UploadTarget {
        name: &private_name,
        ..target
    };
    publication
        .upload_local(
            &local,
            &file,
            stream::iter([Ok(b"abc".to_vec())]).boxed(),
            Some((3, ABC_SHA)),
        )
        .await
        .unwrap();
    repo.publish_manifest(set_id).await.unwrap();
    repo.publish_manifest(set_id).await.unwrap();
    assert!(repo.manifest_ready(set_id).await);

    let session = sqlite_models::MultipartUploadRow {
        build_id: 7,
        job_id: 11,
        attempt: 1,
        name: "new.bin".into(),
        object_key: "prod/artifacts/tmp/7/11/1/new.bin".into(),
        upload_id: "persisted-session".into(),
        size: 3,
        part_size: 5,
        completed: false,
        expires_at: i64::MAX,
    };
    repo.save_multipart(&session).await.unwrap();
    assert_eq!(repo.multipart(&target).await.unwrap(), Some(session));
    repo.complete_multipart(&target).await.unwrap();
    assert!(repo.multipart(&target).await.unwrap().unwrap().completed);
    repo.remove_multipart(&target).await.unwrap();
    assert!(repo.multipart(&target).await.unwrap().is_none());
    let meta = publication
        .upload_local(
            &local,
            &target,
            stream::iter([Ok(b"abc".to_vec())]).boxed(),
            Some((3, ABC_SHA)),
        )
        .await
        .unwrap();
    assert_eq!(meta.state, ArtifactState::Ready);
    assert_eq!(
        repo.pending_upload(&target).await.unwrap().unwrap().sha256,
        ABC_SHA
    );
    let original_lifetime = lifetime(true).await;
    assert!(
        publication
            .upload_local(
                &local,
                &target,
                stream::iter([Err(std::io::Error::other("interrupted reupload"))]).boxed(),
                None,
            )
            .await
            .is_err()
    );
    let original = repo
        .find(7, "new.bin")
        .await
        .unwrap()
        .expect("failed reupload keeps the published artifact");
    assert_eq!(original.state, ArtifactState::Ready);
    assert_eq!(original.sha256, ABC_SHA);
    assert_eq!(lifetime(false).await, original_lifetime);
    let ArtifactDownload::Local(mut original_body) =
        download(&local, None, &original, 300).await.unwrap()
    else {
        panic!("original body")
    };
    assert_eq!(original_body.next().await.unwrap().unwrap(), b"abc");
    let failed = UploadTarget {
        name: "failed.bin",
        ..target
    };
    assert!(
        publication
            .upload_local(
                &local,
                &failed,
                stream::iter([Err(std::io::Error::other("broken upload"))]).boxed(),
                None
            )
            .await
            .is_err()
    );
    assert_eq!(
        repo.pending_upload(&failed).await.unwrap().unwrap().state,
        ArtifactState::Pending
    );
    assert!(
        repo.find(7, "failed.bin").await.unwrap().is_none(),
        "partial local upload is not readable"
    );
    publication
        .upload_local(
            &local,
            &failed,
            stream::iter([Ok(b"abc".to_vec())]).boxed(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        repo.find(7, "failed.bin").await.unwrap().unwrap().state,
        ArtifactState::Ready
    );

    // Historical S3 keys are opaque persisted references; current generation rules
    // must never replace them when signing downloads.
    let mut historical = legacy;
    historical.name = "legacy-s3.bin".into();
    historical.backend = ArtifactBackend::S3;
    historical.path = "old-prefix/artifacts/final/7/3/2/legacy-s3.bin".into();
    repo.record(&historical).await.unwrap();
    let historical = repo.find(7, "legacy-s3.bin").await.unwrap().unwrap();
    let s3 = S3Client::new(&s3_config()).unwrap();
    let ArtifactDownload::Redirect(url) =
        download(&local, Some(&s3), &historical, 300).await.unwrap()
    else {
        panic!("legacy S3 URL")
    };
    assert!(
        url.contains("/historical/old-prefix/artifacts/final/7/3/2/legacy-s3.bin?"),
        "{url}"
    );
    assert!(download(&local, None, &historical, 300).await.is_err());
}

const PARENTS: &str = "INSERT INTO projects (id,name,scm_type,scm_url,created_at,updated_at) VALUES (1,'artifact-contract','git','https://example.com/r',0,0);
    INSERT INTO builds (id,project_id,pipeline_name,number,status,trigger,trigger_detail,snapshot,updated_at) VALUES (7,1,'build',1,'running','manual','{}','{}',0);
    INSERT INTO jobs (id,build_id,stage_index,name,status,attempt,labels) VALUES (11,7,0,'build','running',1,'[]');";

#[tokio::test]
async fn sqlite_prior_artifact_schema_and_keys_survive_publication() {
    let dir = data_dir();
    let prior = Migrator::with_migrations(
        SQLITE_MIGRATIONS
            .migrations
            .iter()
            .filter(|m| m.version <= 12)
            .cloned()
            .collect(),
    );
    let database = SqliteDatabase::open(dir.path(), &prior).await.unwrap();
    sqlx::raw_sql(PARENTS)
        .execute(database.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO artifacts (build_id,name,path,size,sha256,created_at,retention_until) VALUES (7,'legacy.bin','7/legacy.bin',3,?,0,9223372036854775807)")
        .bind(ABC_SHA).execute(database.pool()).await.unwrap();
    LocalObjectStore::new(dir.path().join("artifacts"))
        .put("7/legacy.bin", stream::iter([Ok(b"abc".to_vec())]).boxed())
        .await
        .unwrap();
    database.pool().close().await;
    let persistence = SqlitePersistence::open(dir.path()).await.unwrap();
    let pool = persistence.sqlite_pool_compat();
    assert_artifact_contract(&persistence.artifact_metadata(30), dir.path(), |seed| async move {
        if seed {
            sqlx::query("UPDATE artifacts SET created_at=123, retention_until=456 WHERE build_id=7 AND name='new.bin'")
                .execute(pool).await.unwrap();
        }
        sqlx::query_as("SELECT created_at, retention_until FROM artifacts WHERE build_id=7 AND name='new.bin'")
            .fetch_one(pool).await.unwrap()
    }).await;
    let identity = persistence.into_legacy_bundle().s3_identity;
    identity
        .ensure_compatible(&S3BackendIdentity::from_config(&s3_config()))
        .await
        .unwrap();
    let mut changed = S3BackendIdentity::from_config(&s3_config());
    changed.bucket = "other-bucket".into();
    assert!(identity.ensure_compatible(&changed).await.is_err());
}

/// CI runs this on PostgreSQL 14 and 18 in a dedicated database.
#[tokio::test]
#[ignore = "requires SISYPHUS_TEST_POSTGRES_* connection fields"]
async fn postgres_prior_artifact_schema_and_keys_survive_publication() {
    let read = |field| std::env::var(format!("SISYPHUS_TEST_POSTGRES_{field}")).unwrap();
    let connection = Connection {
        host: read("HOST"),
        port: read("PORT").parse().unwrap(),
        database: read("DATABASE"),
        username: read("USERNAME"),
        password: read("PASSWORD"),
        verify_tls: read("TLS") != "disable",
        ca_path: None,
    };
    let dir = data_dir();
    let database = PostgresDatabase::connect(&connection).await.unwrap();
    // Version 5 is the published PostgreSQL artifact schema, unchanged by #184.
    let prior = Migrator::with_migrations(
        POSTGRES_MIGRATIONS
            .migrations
            .iter()
            .filter(|m| m.version <= 5)
            .cloned()
            .collect(),
    );
    database.migrate(&prior).await.unwrap();
    sqlx::raw_sql(PARENTS)
        .execute(database.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO artifacts (build_id,name,path,size,sha256,created_at,retention_until) VALUES (7,'legacy.bin','7/legacy.bin',3,$1,0,9223372036854775807)")
        .bind(ABC_SHA).execute(database.pool()).await.unwrap();
    LocalObjectStore::new(dir.path().join("artifacts"))
        .put("7/legacy.bin", stream::iter([Ok(b"abc".to_vec())]).boxed())
        .await
        .unwrap();
    database.pool().close().await;
    let persistence =
        PostgresPersistence::open(&connection, &dir.path().join("installation.id"), false)
            .await
            .unwrap();
    let store = persistence.into_legacy_store();
    let pool = store.pool_for_maintenance();
    assert_artifact_contract(&store.artifacts(30), dir.path(), |seed| async move {
        if seed {
            sqlx::query("UPDATE artifacts SET created_at=123, retention_until=456 WHERE build_id=7 AND name='new.bin'")
                .execute(pool).await.unwrap();
        }
        sqlx::query_as("SELECT created_at, retention_until FROM artifacts WHERE build_id=7 AND name='new.bin'")
            .fetch_one(pool).await.unwrap()
    }).await;
    let identity = store.s3_identity();
    identity
        .ensure_compatible(&S3BackendIdentity::from_config(&s3_config()))
        .await
        .unwrap();
    let mut changed = S3BackendIdentity::from_config(&s3_config());
    changed.prefix = "other-prefix".into();
    assert!(identity.ensure_compatible(&changed).await.is_err());
}
