//! Upgrade packages are observed through the persistence object workflow.

#[path = "../../tests/support/tempdir.rs"]
mod test_tempdir;

use futures::{StreamExt, stream};
use sisyphus_store::{
    SqliteStore,
    agents::AgentVersion,
    agents::upgrade_packages::{NewUpgradePackage, TargetArch, TargetOs},
};
use sisyphus_store::{
    database::StoreError,
    object_store::{LocalObjectStore, ObjectError, ObjectStore, ObjectStream},
};

const NAME: &str = "sisyphus-agent-0.1.0-linux-x86_64.tar.gz";
const ABC_SHA: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn package(name: &str) -> NewUpgradePackage {
    NewUpgradePackage {
        package_name: name.into(),
        version: AgentVersion {
            major: 0,
            minor: 1,
            patch: 0,
        },
        target_os: TargetOs::Linux,
        target_arch: TargetArch::X86_64,
    }
}

fn body(data: &[u8]) -> ObjectStream {
    stream::iter(vec![Ok(data.to_vec())]).boxed()
}

async fn read(mut stream: ObjectStream) -> Vec<u8> {
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        bytes.extend(chunk.expect("body chunk"));
    }
    bytes
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uploaded_package_is_listed_and_downloaded_with_measured_metadata() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    let dir = test_tempdir::tempdir_in(root).expect("data dir");
    let persistence = SqliteStore::open(dir.path()).await.expect("open");
    let packages = persistence
        .upgrade_package_store(LocalObjectStore::new(dir.path().join("upgrade-packages")));

    let meta = packages
        .upload(package(NAME), body(b"abc"))
        .await
        .expect("upload");
    assert_eq!(meta.size, 3);
    assert_eq!(meta.sha256, ABC_SHA);
    assert_eq!(packages.list().await.expect("list"), vec![meta.clone()]);
    let (download_meta, stream) = packages.open(NAME).await.expect("download");
    assert_eq!(download_meta, meta);
    assert_eq!(read(stream).await, b"abc");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupted_upload_keeps_existing_package_and_never_publishes_new_metadata() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    let dir = test_tempdir::tempdir_in(root).expect("data dir");
    let persistence = SqliteStore::open(dir.path()).await.expect("open");
    let objects = LocalObjectStore::new(dir.path().join("upgrade-packages"));
    let packages = persistence.upgrade_package_store(objects.clone());
    let original = packages
        .upload(package(NAME), body(b"abc"))
        .await
        .expect("upload");

    for name in [NAME, "sisyphus-agent-0.1.0-linux-aarch64.tar.gz"] {
        let interrupted = stream::iter(vec![
            Ok(b"partial replacement".to_vec()),
            Err(std::io::Error::other("upload interrupted")),
        ])
        .boxed();
        assert!(matches!(
            packages.upload(package(name), interrupted).await,
            Err(StoreError::Io(_))
        ));
    }
    assert_eq!(packages.list().await.expect("list"), vec![original.clone()]);
    let (meta, stream) = packages.open(NAME).await.expect("download original");
    assert_eq!(meta, original);
    assert_eq!(read(stream).await, b"abc");
    assert_eq!(objects.list("").await.expect("objects").len(), 1);
}

async fn replacement_and_deletion_contract(
    packages: sisyphus_store::agents::upgrade_packages::UpgradePackageStore,
    objects: LocalObjectStore,
) {
    packages
        .upload(package(NAME), body(b"old"))
        .await
        .expect("first upload");
    let replacement = packages
        .upload(package(NAME), body(b"abc"))
        .await
        .expect("replacement");
    assert_eq!(replacement.sha256, ABC_SHA);
    assert_eq!(
        packages.list().await.expect("list"),
        vec![replacement.clone()]
    );
    let (meta, stream) = packages.open(NAME).await.expect("download replacement");
    assert_eq!(meta, replacement);
    assert_eq!(read(stream).await, b"abc");
    assert!(packages.delete(NAME).await.expect("delete"));
    assert!(!packages.delete(NAME).await.expect("delete again"));
    assert!(packages.find(NAME).await.expect("metadata").is_none());
    assert!(matches!(
        packages.open(NAME).await,
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        objects.head(NAME).await,
        Err(ObjectError::NotFound(_))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replacement_and_deletion_remove_metadata_and_body() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    let dir = test_tempdir::tempdir_in(root).expect("data dir");
    let persistence = SqliteStore::open(dir.path()).await.expect("open");
    let objects = LocalObjectStore::new(dir.path().join("upgrade-packages"));
    replacement_and_deletion_contract(persistence.upgrade_package_store(objects.clone()), objects)
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsafe_package_names_never_publish_metadata_or_objects() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    let dir = test_tempdir::tempdir_in(root).expect("data dir");
    let persistence = SqliteStore::open(dir.path()).await.expect("open");
    let objects = LocalObjectStore::new(dir.path().join("upgrade-packages"));
    let packages = persistence.upgrade_package_store(objects.clone());
    for name in ["", " ", ".", "..", "a/b", "a\\b", "na\0me"] {
        assert!(
            matches!(
                packages.upload(package(name), body(b"abc")).await,
                Err(StoreError::Invalid(_))
            ),
            "{name:?}"
        );
    }
    assert!(packages.list().await.expect("metadata").is_empty());
    assert!(objects.list("").await.expect("objects").is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires SISYPHUS_TEST_POSTGRES_* connection fields"]
async fn postgres_replacement_and_deletion_follow_same_object_contract() {
    let field = |name: &str| {
        std::env::var(format!("SISYPHUS_TEST_POSTGRES_{name}"))
            .unwrap_or_else(|_| panic!("missing PostgreSQL test field {name}"))
    };
    let connection = sisyphus_storage::postgres::Connection {
        host: field("HOST"),
        port: field("PORT").parse().expect("port"),
        database: field("DATABASE"),
        username: field("USERNAME"),
        password: field("PASSWORD"),
        verify_tls: false,
        ca_path: None,
    };
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    let dir = test_tempdir::tempdir_in(root).expect("data dir");
    let persistence = sisyphus_store::PostgresStore::open(
        &connection,
        &dir.path().join("installation.id"),
        false,
    )
    .await
    .expect("open PostgreSQL");
    let objects = LocalObjectStore::new(dir.path().join("upgrade-packages"));
    replacement_and_deletion_contract(persistence.upgrade_package_store(objects.clone()), objects)
        .await;
}
