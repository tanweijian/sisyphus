//! Historical identity rows remain readable and revocable after repository migration.

use sisyphus_persistence::{
    PostgresPersistence, SqlitePersistence,
    security::{
        audit::{AuditQuery, AuditRepo},
        postgres_auth::PostgresAuth,
        postgres_identity::PostgresIdentity,
        sessions::SessionRepo,
        tokens::PatRepo,
        users::UserRepo,
    },
};
use sisyphus_storage::postgres::Connection;

#[tokio::test]
async fn sqlite_setup_rolls_back_conflicts_and_serializes_concurrent_claims() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    std::fs::create_dir_all(&root).unwrap();
    let dir = tempfile::tempdir_in(root).unwrap();
    let pool = sisyphus_storage::database::SqliteDatabase::open(
        dir.path(),
        &sisyphus_persistence::SQLITE_MIGRATIONS,
    )
    .await
    .unwrap()
    .into_pool();
    sqlx::query("INSERT INTO users (username, password_hash, is_admin, disabled, created_at, updated_at) VALUES ('taken', 'hash', 0, 0, 1, 1)")
        .execute(&pool).await.unwrap();
    let persistence = SqlitePersistence::open(dir.path()).await.unwrap();
    assert!(
        persistence
            .create_first_admin("taken", "new-hash")
            .await
            .is_err()
    );
    assert!(persistence.setup_needed().await.unwrap());
    let (a, b) = tokio::join!(
        persistence.create_first_admin("admin-a", "hash-a"),
        persistence.create_first_admin("admin-b", "hash-b"),
    );
    assert_eq!(
        [a.unwrap(), b.unwrap()]
            .into_iter()
            .filter(|claimed| *claimed)
            .count(),
        1
    );
    assert!(!persistence.setup_needed().await.unwrap());
    let audits: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE event_type = 'user_created'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(audits, 1);
}

#[tokio::test]
async fn sqlite_historical_identity_rows_survive_reopen_and_disable() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    std::fs::create_dir_all(&root).unwrap();
    let dir = tempfile::tempdir_in(root).unwrap();
    let persistence = SqlitePersistence::open(dir.path()).await.unwrap();
    assert!(
        persistence
            .create_first_admin("owner", "hash")
            .await
            .unwrap()
    );
    let pool = persistence
        .into_legacy_bundle()
        .sqlite_pool_compat()
        .clone();
    let id: i64 = sqlx::query_scalar("INSERT INTO users (username, password_hash, is_admin, disabled, created_at, updated_at) VALUES ('legacy', 'stored-phc', 0, 0, 1, 1) RETURNING id")
        .fetch_one(&pool).await.unwrap();
    sqlx::query("INSERT INTO sessions (id_hash, user_id, created_at, expires_at, remember_me) VALUES ('old-session', ?, 1, 9000, 1)")
        .bind(id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO personal_access_tokens (user_id, name, token_hash, expires_at, created_at) VALUES (?, 'old', 'old-pat', NULL, 1)")
        .bind(id).execute(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO audit_log (ts, actor, event_type) VALUES (1, 'legacy', 'login_success')",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;

    let pool = SqlitePersistence::open(dir.path())
        .await
        .unwrap()
        .into_legacy_bundle()
        .sqlite_pool_compat()
        .clone();
    let users = UserRepo::new(pool.clone());
    let sessions = SessionRepo::new(pool.clone());
    let pats = PatRepo::new(pool.clone());
    let audit = AuditRepo::new(pool);
    assert_eq!(
        users
            .get_by_username("legacy")
            .await
            .unwrap()
            .unwrap()
            .password_hash,
        "stored-phc"
    );
    assert!(
        sessions
            .get_valid("old-session", 10)
            .await
            .unwrap()
            .unwrap()
            .remember_me
    );
    assert_eq!(
        pats.find_valid_by_hash("old-pat", 10)
            .await
            .unwrap()
            .unwrap()
            .user_id,
        id
    );
    let events = audit
        .query(
            &AuditQuery {
                user: Some("legacy".into()),
                ..Default::default()
            },
            10,
            0,
        )
        .await
        .unwrap();
    assert_eq!(events[0].event, "login_success");
    users.set_disabled(id, true).await.unwrap();
    assert!(
        sessions
            .get_valid("old-session", 10)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        pats.find_valid_by_hash("old-pat", 10)
            .await
            .unwrap()
            .is_none()
    );
}

/// Run against an empty disposable PostgreSQL database supplied by CI.
#[tokio::test]
#[ignore = "requires SISYPHUS_TEST_POSTGRES_* connection fields"]
async fn postgres_historical_identity_rows_survive_reopen_and_disable() {
    let read = |name: &str| {
        std::env::var(format!("SISYPHUS_TEST_POSTGRES_{name}"))
            .expect("PostgreSQL test configuration")
    };
    let connection = Connection {
        host: read("HOST"),
        port: read("PORT").parse().unwrap(),
        database: read("DATABASE"),
        username: read("USERNAME"),
        password: read("PASSWORD"),
        verify_tls: read("TLS") != "disable",
        ca_path: None,
    };
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    std::fs::create_dir_all(&root).unwrap();
    let dir = tempfile::tempdir_in(root).unwrap();
    let identity = dir.path().join("installation.id");
    std::fs::write(&identity, "identity-contract").unwrap();
    let persistence = PostgresPersistence::open(&connection, &identity, false)
        .await
        .unwrap();
    let seed_pool = sisyphus_storage::database::PostgresDatabase::connect(&connection)
        .await
        .unwrap()
        .into_pool();
    sqlx::query("INSERT INTO users (username, password_hash, is_admin, disabled, created_at, updated_at) VALUES ('taken', 'hash', FALSE, FALSE, 1, 1)")
        .execute(&seed_pool).await.unwrap();
    assert!(
        persistence
            .create_first_admin("taken", "new-hash", "identity-contract")
            .await
            .is_err()
    );
    assert!(persistence.setup_needed().await.unwrap());
    let (a, b) = tokio::join!(
        persistence.create_first_admin("owner-a", "hash-a", "identity-contract"),
        persistence.create_first_admin("owner-b", "hash-b", "identity-contract"),
    );
    assert_eq!(
        [a.unwrap(), b.unwrap()]
            .into_iter()
            .filter(|claimed| *claimed)
            .count(),
        1
    );
    let audits: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE event_type = 'user_created'")
            .fetch_one(&seed_pool)
            .await
            .unwrap();
    assert_eq!(audits, 1);
    seed_pool.close().await;
    let pool = persistence
        .into_legacy_store()
        .pool_for_maintenance()
        .clone();
    let id: i64 = sqlx::query_scalar("INSERT INTO users (username, password_hash, is_admin, disabled, created_at, updated_at) VALUES ('legacy', 'stored-phc', FALSE, FALSE, 1, 1) RETURNING id")
        .fetch_one(&pool).await.unwrap();
    sqlx::query("INSERT INTO sessions (id_hash, user_id, created_at, expires_at, remember_me) VALUES ('old-session', $1, 1, 9000000000000, TRUE)")
        .bind(id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO personal_access_tokens (user_id, name, token_hash, expires_at, created_at) VALUES ($1, 'old', 'old-pat', NULL, 1)")
        .bind(id).execute(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO audit_log (ts, actor, event_type) VALUES (1, 'legacy', 'login_success')",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;

    let pool = PostgresPersistence::open(&connection, &identity, true)
        .await
        .unwrap()
        .into_legacy_store()
        .pool_for_maintenance()
        .clone();
    let auth = PostgresAuth::new(pool.clone());
    let business = PostgresIdentity::new(pool);
    assert_eq!(
        auth.user_by_name("legacy")
            .await
            .unwrap()
            .unwrap()
            .password_hash,
        "stored-phc"
    );
    assert_eq!(
        auth.session_user("old-session").await.unwrap().unwrap().id,
        id
    );
    assert_eq!(
        business
            .find_valid_pat("old-pat", 10)
            .await
            .unwrap()
            .unwrap()
            .id,
        id
    );
    let events = business
        .query_audit(
            &AuditQuery {
                user: Some("legacy".into()),
                ..Default::default()
            },
            10,
            0,
        )
        .await
        .unwrap();
    assert_eq!(events[0].event, "login_success");
    business.set_user_disabled(id, true).await.unwrap();
    assert!(auth.session_user("old-session").await.unwrap().is_none());
    assert!(
        business
            .find_valid_pat("old-pat", 10)
            .await
            .unwrap()
            .is_none()
    );
}

/// Upgrade from the original published migration without changing a stored credential.
#[tokio::test]
#[ignore = "requires SISYPHUS_TEST_POSTGRES_* connection fields"]
async fn postgres_prior_schema_upgrades_without_losing_users() {
    use sqlx::{
        PgPool,
        migrate::Migrator,
        postgres::{PgConnectOptions, PgSslMode},
    };

    let read = |name: &str| {
        std::env::var(format!("SISYPHUS_TEST_POSTGRES_{name}"))
            .expect("PostgreSQL test configuration")
    };
    let connection = Connection {
        host: read("HOST"),
        port: read("PORT").parse().unwrap(),
        database: read("DATABASE"),
        username: read("USERNAME"),
        password: read("PASSWORD"),
        verify_tls: read("TLS") != "disable",
        ca_path: None,
    };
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
    Migrator::with_migrations(vec![
        sisyphus_persistence::POSTGRES_MIGRATIONS.migrations[0].clone(),
    ])
    .run(&pool)
    .await
    .expect("first published schema");
    sqlx::query("INSERT INTO users (username, password_hash, is_admin, created_at, updated_at) VALUES ('legacy-owner', 'legacy-hash', TRUE, 1, 1)")
        .execute(&pool).await.expect("legacy user");
    pool.close().await;

    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    std::fs::create_dir_all(&root).unwrap();
    let dir = tempfile::tempdir_in(root).unwrap();
    let persistence =
        PostgresPersistence::open(&connection, &dir.path().join("installation.id"), false)
            .await
            .expect("forward migration");
    let pool = persistence
        .into_legacy_store()
        .pool_for_maintenance()
        .clone();
    let user = PostgresAuth::new(pool.clone())
        .user_by_name("legacy-owner")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(user.password_hash, "legacy-hash");
    assert!(
        PostgresIdentity::new(pool)
            .list_users()
            .await
            .unwrap()
            .iter()
            .any(|row| row.username == "legacy-owner")
    );
}
