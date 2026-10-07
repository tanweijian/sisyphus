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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_database_first_setup_recovers_and_enables_login_without_restart() {
    database_first_setup_recovers_and_enables_login_without_restart(
        serde_json::json!({"database_backend":"sqlite"}),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires an empty SISYPHUS_TEST_POSTGRES_* database"]
async fn postgres_database_first_setup_recovers_and_enables_login_without_restart() {
    let read = |name: &str| {
        std::env::var(format!("SISYPHUS_TEST_POSTGRES_{name}")).expect("PostgreSQL fixture")
    };
    database_first_setup_recovers_and_enables_login_without_restart(serde_json::json!({
        "database_backend":"postgresql", "postgres": {
            "host":read("HOST"), "port":read("PORT").parse::<u16>().unwrap(),
            "database":read("DATABASE"), "username":read("USERNAME"),
            "password":read("PASSWORD"), "tls":read("TLS")
        }
    }))
    .await;
}

async fn database_first_setup_recovers_and_enables_login_without_restart(
    choice: serde_json::Value,
) {
    rustls::crypto::ring::default_provider()
        .install_default()
        .ok();
    let dir = test_tempdir::tempdir().unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let server = start_runtime(dir.path(), "", "").await;
    assert!(!dir.path().join("sisyphus.db").exists());
    let token = std::fs::read_to_string(dir.path().join("process-test.log"))
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix(TOKEN_LINE))
        .unwrap()
        .to_owned();
    let verify = client
        .post(format!("{}/api/v1/auth/setup/verify", server.base))
        .header("sec-fetch-site", "same-origin")
        .header("content-type", "application/json")
        .body(serde_json::json!({"token": token}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(verify.status(), 204);
    let cookie = verify.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let prepare = client
        .post(format!("{}/api/v1/auth/setup/database", server.base))
        .header("cookie", &cookie)
        .header("sec-fetch-site", "same-origin")
        .header("content-type", "application/json")
        .body(choice.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(prepare.status(), 200, "{}", prepare.text().await.unwrap());
    drop(server);
    let server = start_runtime(dir.path(), "", "").await;
    let old_token = token;
    let old_grant = cookie;
    let token = std::fs::read_to_string(dir.path().join("process-test.log"))
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix(TOKEN_LINE))
        .unwrap()
        .to_owned();
    assert_ne!(old_token, token);
    let invalid = client
        .post(format!("{}/api/v1/auth/setup/verify", server.base))
        .header("sec-fetch-site", "same-origin")
        .header("content-type", "application/json")
        .body(serde_json::json!({"token": old_token}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), 401);
    let invalid_grant = client
        .get(format!("{}/api/v1/auth/setup/config", server.base))
        .header("cookie", old_grant)
        .send()
        .await
        .unwrap();
    assert_eq!(invalid_grant.status(), 401);
    let verify = client
        .post(format!("{}/api/v1/auth/setup/verify", server.base))
        .header("sec-fetch-site", "same-origin")
        .header("content-type", "application/json")
        .body(serde_json::json!({"token": token}).to_string())
        .send()
        .await
        .unwrap();
    let cookie = verify.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let config = client
        .get(format!("{}/api/v1/auth/setup/config", server.base))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    let config: serde_json::Value = serde_json::from_str(&config.text().await.unwrap()).unwrap();
    assert_eq!(config["state"], "database_ready");
    let complete = client
        .post(format!("{}/api/v1/auth/setup/complete", server.base))
        .header("cookie", &cookie)
        .header("sec-fetch-site", "same-origin")
        .header("content-type", "application/json")
        .body(r#"{"username":"owner","password":"owner-password","retention_days":14}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(complete.status(), 201);
    let completed: serde_json::Value =
        serde_json::from_str(&complete.text().await.unwrap()).unwrap();
    assert_eq!(completed["restart_required"], false);
    let login = client
        .post(format!("{}/api/v1/auth/login", server.base))
        .header("content-type", "application/json")
        .body(r#"{"username":"owner","password":"owner-password"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), 200, "{}", login.text().await.unwrap());
    let cookie = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    assert_eq!(
        client
            .get(format!("{}/api/v1/projects", server.base))
            .header("cookie", cookie)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    if choice["database_backend"] == "postgresql" {
        assert!(!dir.path().join("sisyphus.db").exists())
    }
}

struct RunningServer {
    child: std::process::Child,
    base: String,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().expect("reap server");
    }
}

async fn start_runtime(
    data_dir: &Path,
    registration_env: &str,
    metrics_env: &str,
) -> RunningServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let log = data_dir.join("process-test.log");
    let output = std::fs::File::create(&log).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_sisyphus-server"))
        .args([
            "--rest-addr",
            &address.to_string(),
            "--grpc-addr",
            "127.0.0.1:0",
            "--data-dir",
        ])
        .arg(data_dir)
        .arg("--config-dir")
        .arg(data_dir)
        .env("SISYPHUS_REGISTRATION_ENABLED", registration_env)
        .env("SISYPHUS_METRICS_AUTH", metrics_env)
        .stdout(output.try_clone().unwrap())
        .stderr(output)
        .spawn()
        .unwrap();
    let server = RunningServer {
        child,
        base: format!("http://{address}"),
    };
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_ok() {
            return server;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "Server did not start: {}",
        std::fs::read_to_string(log).unwrap()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saved_settings_change_real_process_behavior_after_restart_and_ignore_old_env() {
    rustls::crypto::ring::default_provider()
        .install_default()
        .ok();
    let dir = test_tempdir::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config.toml"),
        "[database]\nbackend = 'sqlite'\n",
    )
    .unwrap();
    let store = sqlite_fixture::migrated_bundle(dir.path()).await.unwrap();
    store
        .users()
        .create_first_admin(
            "owner",
            &sisyphus_server::auth::hash_password("owner-password").await,
        )
        .await
        .unwrap()
        .unwrap();
    store.pool().close().await;
    drop(store);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let server = start_runtime(dir.path(), "true", "false").await;
    assert_eq!(
        client
            .get(format!("{}/metrics", server.base))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let register = serde_json::json!({"username":"process-user","password":"process-password"});
    assert_eq!(
        client
            .post(format!("{}/api/v1/auth/register", server.base))
            .header("content-type", "application/json")
            .body(register.to_string())
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let login = client
        .post(format!("{}/api/v1/auth/login", server.base))
        .header("content-type", "application/json")
        .body(serde_json::json!({"username":"owner","password":"owner-password"}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), 200);
    let cookie = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let update = client
        .put(format!("{}/api/v1/config/instance", server.base))
        .header("cookie", &cookie)
        .header("sec-fetch-site", "same-origin")
        .header("content-type", "application/json")
        .body(serde_json::json!({"registration_enabled":true,"metrics_auth":false}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(update.status(), 200);
    assert_eq!(
        client
            .get(format!("{}/metrics", server.base))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        client
            .post(format!("{}/api/v1/auth/register", server.base))
            .header("content-type", "application/json")
            .body(register.to_string())
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    drop(server);

    let restarted = start_runtime(dir.path(), "false", "true").await;
    assert_eq!(
        client
            .get(format!("{}/metrics", restarted.base))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .post(format!("{}/api/v1/auth/register", restarted.base))
            .header("content-type", "application/json")
            .body(register.to_string())
            .send()
            .await
            .unwrap()
            .status(),
        201
    );
    let settings = client
        .get(format!("{}/api/v1/config/instance", restarted.base))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(settings.status(), 200);
    let settings: serde_json::Value =
        serde_json::from_str(&settings.text().await.unwrap()).unwrap();
    assert_eq!(settings["saved"], settings["effective"]);
    assert_eq!(
        settings["effective"],
        serde_json::json!({"registration_enabled":true,"metrics_auth":false})
    );
    assert_eq!(settings["restart_required"], false);
    drop(restarted);

    // The old flags are absent from the actual CLI, not merely ignored by a
    // test-side configuration loader.
    for flag in ["--registration-enabled", "--metrics-auth"] {
        assert!(
            !Command::new(env!("CARGO_BIN_EXE_sisyphus-server"))
                .args([flag, "true"])
                .output()
                .unwrap()
                .status
                .success()
        );
    }
}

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
    // A completed fresh installation has an explicit saved database choice;
    // a database file alone is not evidence that preparation was saved.
    std::fs::write(
        dir.path().join("config.toml"),
        "[database]\nbackend = 'sqlite'\n",
    )
    .unwrap();

    let (initialized_log, initialized_output) = launch_once(dir.path());
    assert!(!initialized_log.contains(TOKEN_LINE));
    assert!(
        !initialized_output.contains(TOKEN_LINE),
        "initialized server must not issue a token"
    );
}
