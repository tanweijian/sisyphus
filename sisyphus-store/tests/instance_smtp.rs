//! Credential retention must observe the value protected by the settings lock.

#[path = "common/tempdir.rs"]
mod test_tempdir;

use sisyphus_storage::postgres::Connection;
use sisyphus_store::{
    PostgresStore, SqliteStore,
    instance_settings::{InstanceSettingsRepo, SmtpPasswordUpdate, SmtpSettingsUpdate},
    smtp_config::SmtpTls,
};

fn update(password: SmtpPasswordUpdate) -> SmtpSettingsUpdate {
    SmtpSettingsUpdate {
        host: "mail.example.com".into(),
        port: 587,
        username: Some("mail-user".into()),
        tls: SmtpTls::StartTls,
        from_address: "CI Bot <ci@example.com>".into(),
        password,
    }
}

async fn credentials_under_lock(
    repo: InstanceSettingsRepo,
    commit_replacement: impl std::future::Future<Output = Result<(), sqlx::Error>>,
) {
    let keep = repo.set_smtp(update(SmtpPasswordUpdate::Keep), "keeper", 3);
    tokio::pin!(keep);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut keep)
            .await
            .is_err(),
        "the competing update must wait for the write lock"
    );
    commit_replacement.await.expect("commit replacement");
    let saved = keep.await.expect("keep latest credential");
    assert_eq!(saved.password_ciphertext, Some(vec![2]));
    assert_eq!(
        repo.get_smtp()
            .await
            .expect("read")
            .expect("configured")
            .password_ciphertext,
        Some(vec![2])
    );
    repo.set_smtp(update(SmtpPasswordUpdate::Clear), "clearer", 4)
        .await
        .expect("clear");
    let saved = repo
        .set_smtp(update(SmtpPasswordUpdate::Keep), "keeper", 5)
        .await
        .expect("keep cleared credential");
    assert!(saved.password_ciphertext.is_none());
    repo.set_smtp(update(SmtpPasswordUpdate::Replace(vec![3])), "replacer", 6)
        .await
        .expect("replace");
    assert_eq!(
        repo.get_smtp()
            .await
            .expect("read")
            .expect("configured")
            .password_ciphertext,
        Some(vec![3])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_smtp_keep_observes_the_latest_locked_credential() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    let dir = test_tempdir::tempdir_in(root).expect("data dir");
    let store = SqliteStore::open(dir.path()).await.expect("open");
    let repo = store.instance_settings();
    repo.set_smtp(update(SmtpPasswordUpdate::Replace(vec![1])), "initial", 1)
        .await
        .expect("initial");
    let mut tx = store
        .pool()
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("lock");
    // An uncommitted writer exposes the old value to any premature read.
    sqlx::query("UPDATE instance_settings SET smtp_password_ciphertext = ? WHERE id = 1")
        .bind(vec![2_u8])
        .execute(&mut *tx)
        .await
        .expect("replacement fixture");
    credentials_under_lock(repo, tx.commit()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires SISYPHUS_TEST_POSTGRES_* connection fields and a disposable database"]
async fn postgres_smtp_keep_observes_the_latest_locked_credential() {
    let field = |name: &str| {
        std::env::var(format!("SISYPHUS_TEST_POSTGRES_{name}"))
            .unwrap_or_else(|_| panic!("missing PostgreSQL test field {name}"))
    };
    let connection = Connection {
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
    let store = PostgresStore::open(&connection, &dir.path().join("installation.id"), false)
        .await
        .expect("open");
    let repo = store.instance_settings();
    repo.set_smtp(update(SmtpPasswordUpdate::Replace(vec![1])), "initial", 1)
        .await
        .expect("initial");
    let mut tx = store.pool().begin().await.expect("begin");
    sqlx::query("UPDATE instance_settings SET smtp_password_ciphertext = $1 WHERE id = 1")
        .bind(vec![2_u8])
        .execute(&mut *tx)
        .await
        .expect("replacement fixture locks the row");
    credentials_under_lock(repo, tx.commit()).await;
}
