//! Exercise the actual Server process output across fresh, restarted and completed runs.

#[path = "common/sqlite.rs"]
mod sqlite_fixture;

#[path = "common/tempdir.rs"]
mod test_tempdir;

use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const TOKEN_LINE: &str = "Sisyphus Setup Token (本次启动有效): ";

fn launch_once(data_dir: &Path) -> (String, String) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("reserve REST port");
    let address = listener.local_addr().unwrap();
    drop(listener);

    let mut child = Command::new(env!("CARGO_BIN_EXE_sisyphus-server"))
        .arg("--config-dir")
        .arg(data_dir)
        .arg("--data-dir")
        .arg(data_dir)
        .arg("--rest-addr")
        .arg(address.to_string())
        .arg("--grpc-addr")
        .arg("127.0.0.1:0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start server");
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let stdout_reader = std::thread::spawn(move || {
        let mut text = String::new();
        stdout.read_to_string(&mut text).unwrap();
        text
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut text = String::new();
        stderr.read_to_string(&mut text).unwrap();
        text
    });

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut ready = false;
    while Instant::now() < deadline {
        if TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_ok() {
            ready = true;
            break;
        }
        if child.try_wait().unwrap().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    child.kill().ok();
    child.wait().expect("reap server");
    let out = stdout_reader.join().unwrap();
    let err = stderr_reader.join().unwrap();
    assert!(ready, "server did not bind REST port");
    (out, err)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startup_prints_one_rotating_token_only_until_setup_completes() {
    // Keep every test-created file inside the repository.
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    let dir = test_tempdir::tempdir_in(target).expect("temporary repo data directory");
    let (first_log, first_output) = launch_once(dir.path());
    let first_tokens: Vec<_> = first_output
        .lines()
        .filter_map(|line| line.strip_prefix(TOKEN_LINE))
        .collect();
    assert_eq!(
        first_tokens.len(),
        1,
        "one dedicated token line on first start"
    );
    assert_eq!(first_tokens[0].len(), 43, "256 random bits in base64url");
    assert!(
        !first_log.contains(first_tokens[0]),
        "ordinary tracing output must omit token"
    );

    let (second_log, second_output) = launch_once(dir.path());
    let second_tokens: Vec<_> = second_output
        .lines()
        .filter_map(|line| line.strip_prefix(TOKEN_LINE))
        .collect();
    assert_eq!(
        second_tokens.len(),
        1,
        "one dedicated token line after restart"
    );
    assert!(
        first_tokens[0] != second_tokens[0],
        "restart must rotate token"
    );
    assert!(!second_log.contains(second_tokens[0]));

    let pool = sqlite_fixture::migrated_pool(dir.path()).await.unwrap();
    let hash = sisyphus_server::auth::hash_password("owner-password").await;
    let created = sisyphus_store::security::users::UserRepo::new(pool.clone())
        .create_first_admin("owner", &hash)
        .await
        .unwrap();
    assert!(created.is_some());
    pool.close().await;

    let (initialized_log, initialized_output) = launch_once(dir.path());
    assert!(!initialized_log.contains(TOKEN_LINE));
    assert!(
        !initialized_output.contains(TOKEN_LINE),
        "initialized server must not issue a token"
    );
}
