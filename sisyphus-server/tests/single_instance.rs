//! End-to-end single-instance tests using independent Server processes.

#[path = "common/tempdir.rs"]
mod test_tempdir;

use std::{
    fs::OpenOptions,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Server(Child);

impl Server {
    fn start(data_dir: &Path) -> Self {
        let child = Command::new(env!("CARGO_BIN_EXE_sisyphus-server"))
            .arg("--config-dir")
            .arg(data_dir)
            .arg("--data-dir")
            .arg(data_dir)
            .arg("--rest-addr")
            .arg("127.0.0.1:0")
            .arg("--grpc-addr")
            .arg("127.0.0.1:0")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start Server process");
        Self(child)
    }

    fn wait_for_exit(&mut self) -> std::process::ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.0.try_wait().expect("poll Server") {
                return status;
            }
            assert!(Instant::now() < deadline, "Server did not exit");
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn start_postgres(
        data_dir: &Path,
        connection: &sisyphus_storage::postgres::Connection,
    ) -> Self {
        let child = Command::new(env!("CARGO_BIN_EXE_sisyphus-server"))
            .arg("--config-dir")
            .arg(data_dir)
            .arg("--data-dir")
            .arg(data_dir)
            .arg("--rest-addr")
            .arg("127.0.0.1:0")
            .arg("--grpc-addr")
            .arg("127.0.0.1:0")
            .env("SISYPHUS_DATABASE_BACKEND", "postgresql")
            .env("SISYPHUS_POSTGRES_HOST", &connection.host)
            .env("SISYPHUS_POSTGRES_PORT", connection.port.to_string())
            .env("SISYPHUS_POSTGRES_DATABASE", &connection.database)
            .env("SISYPHUS_POSTGRES_USERNAME", &connection.username)
            .env("SISYPHUS_POSTGRES_PASSWORD", &connection.password)
            .env("SISYPHUS_POSTGRES_TLS", "disable")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start PostgreSQL Server process");
        Self(child)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn data_dir_is_locked(path: &Path) -> bool {
    OpenOptions::new()
        .write(true)
        .open(path)
        .is_ok_and(|file| file.try_lock().is_err())
}

async fn wait_for_database_lock(server: &mut Server, store: &sisyphus_store::PostgresStore) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            server
                .0
                .try_wait()
                .expect("poll PostgreSQL Server")
                .is_none(),
            "PostgreSQL Server exited before acquiring the database lock"
        );
        let mut db = store.pool().acquire().await.expect("pool");
        let acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(1936287078, 1)")
            .fetch_one(&mut *db)
            .await
            .expect("probe advisory lock");
        if !acquired {
            break;
        }
        let released: bool = sqlx::query_scalar("SELECT pg_advisory_unlock(1936287078, 1)")
            .fetch_one(&mut *db)
            .await
            .expect("release probe lock");
        assert!(released);
        assert!(
            Instant::now() < deadline,
            "Server did not acquire database lock"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[test]
fn two_server_processes_cannot_share_a_data_directory() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/.test-temp");
    std::fs::create_dir_all(&root).expect("test root");
    let dir = test_tempdir::tempdir_in(root).expect("data directory");
    let mut first = Server::start(dir.path());
    let lock_path = dir.path().join("server.lock");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            first.0.try_wait().expect("poll first Server").is_none(),
            "first Server exited before acquiring the data directory lock"
        );
        if data_dir_is_locked(&lock_path) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "first Server did not acquire lock"
        );
        thread::sleep(Duration::from_millis(25));
    }

    let mut second = Server::start(dir.path());
    assert_eq!(second.wait_for_exit().code(), Some(2));
    assert!(
        first.0.try_wait().expect("poll first Server").is_none(),
        "the first Server must keep running"
    );

    drop(first);
    let mut restarted = Server::start(dir.path());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            restarted
                .0
                .try_wait()
                .expect("poll restarted Server")
                .is_none(),
            "Server could not restart after lock release"
        );
        if data_dir_is_locked(&lock_path) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "restarted Server did not acquire lock"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires SISYPHUS_TEST_POSTGRES_* connection fields"]
async fn two_postgres_server_processes_cannot_share_an_installation() {
    use sisyphus_storage::postgres::Connection;

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/.test-temp");
    std::fs::create_dir_all(&root).expect("test root");
    let first_dir = test_tempdir::tempdir_in(&root).expect("first data directory");
    let second_dir = test_tempdir::tempdir_in(&root).expect("second data directory");
    let read = |name: &str| {
        std::env::var(format!("SISYPHUS_TEST_POSTGRES_{name}")).expect("PostgreSQL test setting")
    };
    let connection = Connection {
        host: read("HOST"),
        port: read("PORT").parse().expect("port"),
        database: read("DATABASE"),
        username: read("USERNAME"),
        password: read("PASSWORD"),
        verify_tls: false,
        ca_path: None,
    };
    for dir in [&first_dir, &second_dir] {
        std::fs::write(dir.path().join("installation.id"), "same-installation")
            .expect("installation identity");
    }
    let persistence = sisyphus_store::PostgresStore::open(
        &connection,
        &first_dir.path().join("installation.id"),
        false,
    )
    .await
    .expect("initialize database");
    let store = persistence;
    for initialized in [false, true] {
        if initialized {
            assert!(
                store
                    .create_first_admin("owner", "hash", "same-installation")
                    .await
                    .expect("first admin")
            );
            for dir in [&first_dir, &second_dir] {
                std::fs::write(dir.path().join("installation.complete"), "complete").unwrap();
            }
        }
        let mut first = Server::start_postgres(first_dir.path(), &connection);
        wait_for_database_lock(&mut first, &store).await;
        let mut second = Server::start_postgres(second_dir.path(), &connection);
        assert_eq!(second.wait_for_exit().code(), Some(2));
        assert!(
            first.0.try_wait().expect("poll first Server").is_none(),
            "first PostgreSQL Server must keep running"
        );
        drop(first);
        let mut restarted = Server::start_postgres(second_dir.path(), &connection);
        wait_for_database_lock(&mut restarted, &store).await;
        drop(restarted);
    }
}
