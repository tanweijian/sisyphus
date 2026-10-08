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
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let bucket = tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().route(
                "/artifacts",
                axum::routing::head(|| async { axum::http::StatusCode::OK }),
            ),
        )
        .await
        .unwrap();
    });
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
        .body(serde_json::json!({"username":"owner","password":"owner-password","retention_days":14,"log_retention_days":21,
            "s3":{"endpoint":endpoint,"region":"us-east-1","bucket":"artifacts","access_key_id":"process-key","secret_access_key":"process-storage-secret"}}).to_string())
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
    let saved = client
        .get(format!("{}/api/v1/config/s3", server.base))
        .header("cookie", cookie)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let saved: serde_json::Value = serde_json::from_str(&saved).unwrap();
    assert_eq!(saved["saved"], saved["effective"]);
    assert_eq!(saved["restart_required"], false);
    assert_eq!(saved["configured"], true);
    assert_eq!(saved["effective"]["build_data_backend"], "local");
    assert!(!saved.to_string().contains("process-storage-secret"));
    assert!(
        !std::fs::read_to_string(dir.path().join("config.toml"))
            .unwrap()
            .contains("process-key")
    );
    drop(server);
    let server = start_runtime(dir.path(), "", "").await;
    let restored = client
        .get(format!("{}/api/v1/config/s3", server.base))
        .header("cookie", cookie)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let restored: serde_json::Value = serde_json::from_str(&restored).unwrap();
    assert_eq!(saved, restored);
    assert!(
        !std::fs::read_to_string(dir.path().join("process-test.log"))
            .unwrap()
            .contains("process-storage-secret")
    );
    let cookie = cookie.to_owned();
    let initial = process_json(
        &client,
        &server,
        &cookie,
        "GET",
        "/api/v1/config/instance",
        None,
    )
    .await;
    assert_eq!(initial["saved"]["runtime"]["retention_days"], 14);
    assert_eq!(initial["effective"]["runtime"]["log_retention_days"], 21);
    assert_eq!(
        initial["restart_required"], false,
        "Setup values apply on first activation"
    );
    assert!(
        !std::fs::read_to_string(dir.path().join("config.toml"))
            .unwrap()
            .contains("[retention]")
    );

    process_json(
        &client,
        &server,
        &cookie,
        "POST",
        "/api/v1/projects",
        Some(serde_json::json!({"name":"retention-history", "scm_type":"none", "scm_url":""})),
    )
    .await;
    let (artifact, archive) = seed_retention_history(dir.path(), &choice).await;
    // The data is ten days old. First activation uses 14/21 days, so both survive.
    drop(server);
    let server = start_runtime(dir.path(), "", "").await;
    let artifacts_path = "/api/v1/projects/retention-history/pipelines/fixture/builds/1/artifacts";
    let retained = process_json(&client, &server, &cookie, "GET", artifacts_path, None).await;
    assert_eq!(retained["items"].as_array().unwrap().len(), 2);
    assert!(artifact.is_file());
    assert!(archive.is_file());

    let saved = process_json(&client, &server, &cookie, "PUT", "/api/v1/config/instance", Some(serde_json::json!({"runtime":{
        "orphan_grace_minutes":10,"poll_interval_minutes":5,"retention_days":7,"log_retention_days":14
    }}))).await;
    assert_eq!(saved["effective"]["runtime"]["retention_days"], 14);
    assert_eq!(saved["restart_required"], true);
    assert_eq!(
        process_json(&client, &server, &cookie, "GET", artifacts_path, None).await,
        retained
    );
    assert!(artifact.is_file());
    drop(server);
    let server = start_runtime(dir.path(), "", "").await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while artifact.exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let remaining = process_json(&client, &server, &cookie, "GET", artifacts_path, None).await;
    assert_eq!(remaining["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        remaining["items"][0]["backend"], "s3",
        "S3 artifacts remain permanent"
    );
    assert!(
        !artifact.exists(),
        "restart applies local artifact retention"
    );
    assert!(archive.is_file(), "log archive retention is independent");
    assert_eq!(
        process_json(
            &client,
            &server,
            &cookie,
            "GET",
            "/api/v1/config/instance",
            None
        )
        .await["restart_required"],
        false
    );

    process_json(&client, &server, &cookie, "PUT", "/api/v1/config/instance", Some(serde_json::json!({"runtime":{
        "orphan_grace_minutes":10,"poll_interval_minutes":5,"retention_days":7,"log_retention_days":5
    }}))).await;
    assert!(archive.is_file());
    drop(server);
    let server = start_runtime(dir.path(), "", "").await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while archive.exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !archive.exists(),
        "restart applies the independent archive retention"
    );
    assert_eq!(
        process_json(&client, &server, &cookie, "GET", artifacts_path, None).await["items"][0]["backend"],
        "s3"
    );
    bucket.abort();
}

async fn process_json(
    client: &reqwest::Client,
    server: &RunningServer,
    cookie: &str,
    method: &str,
    path: &str,
    body: Option<serde_json::Value>,
) -> serde_json::Value {
    let mut request = client
        .request(method.parse().unwrap(), format!("{}{path}", server.base))
        .header("cookie", cookie)
        .header("sec-fetch-site", "same-origin");
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .body(body.to_string());
    }
    let response = request.send().await.unwrap();
    let status = response.status();
    let text = response.text().await.unwrap();
    assert!(status.is_success(), "{method} {path}: {status} {text}");
    serde_json::from_str(&text).unwrap()
}

/// Arrange historical data that cannot be backdated through HTTP. All assertions
/// use the real Server's HTTP surface or the actual retained object bytes.
async fn seed_retention_history(
    data: &Path,
    choice: &serde_json::Value,
) -> (std::path::PathBuf, std::path::PathBuf) {
    use sha2::{Digest, Sha256};
    let artifact = data.join("artifacts/214000/old.bin");
    let archive = data.join("log-archives/214000/events.gz");
    std::fs::create_dir_all(artifact.parent().unwrap()).unwrap();
    std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
    std::fs::write(&artifact, b"history").unwrap();
    std::fs::write(&archive, b"history").unwrap();
    let index = archive.with_extension("index.json");
    std::fs::write(&index, b"{}").unwrap();
    let old = sisyphus_store::database::now_ms() - 10 * 86_400_000;
    let sha = format!("{:x}", Sha256::digest(b"history"));
    macro_rules! seed {
        ($pool:expr) => {{
            sqlx::query("INSERT INTO builds (id, project_id, pipeline_name, number, status, trigger, trigger_detail, snapshot, updated_at, finished_at) SELECT 214000, id, 'fixture', 1, 'succeeded', 'manual', '{}', '{}', $1, $1 FROM projects WHERE name='retention-history'")
                .bind(old).execute(&$pool).await.unwrap();
            sqlx::query("INSERT INTO jobs (id, build_id, stage_index, name, status, attempt, labels, finished_at) VALUES (214000, 214000, 0, 'compile', 'succeeded', 1, '[]', $1)")
                .bind(old).execute(&$pool).await.unwrap();
            sqlx::query("INSERT INTO artifacts (build_id, name, path, size, sha256, created_at, retention_until, backend) VALUES (214000, 'old.bin', '214000/old.bin', 7, $2, $1, 0, 'local'), (214000, 'remote.bin', 'remote.bin', 7, $2, $1, 9223372036854775807, 's3')")
                .bind(old).bind(&sha).execute(&$pool).await.unwrap();
            sqlx::query("INSERT INTO log_archives (job_id, attempt, state, path, index_path, size, sha256, created_at, execution_finished_at) VALUES (214000, 1, 'ready', $1, $2, 7, $3, $4, $4)")
                .bind(archive.display().to_string()).bind(index.display().to_string()).bind(&sha).bind(old)
                .execute(&$pool).await.unwrap();
        }}
    }
    if choice["database_backend"] == "postgresql" {
        let pg = &choice["postgres"];
        let options = sqlx::postgres::PgConnectOptions::new()
            .host(pg["host"].as_str().unwrap())
            .port(pg["port"].as_u64().unwrap() as u16)
            .database(pg["database"].as_str().unwrap())
            .username(pg["username"].as_str().unwrap())
            .password(pg["password"].as_str().unwrap())
            .ssl_mode(sqlx::postgres::PgSslMode::Disable);
        let pool = sqlx::PgPool::connect_with(options).await.unwrap();
        seed!(pool);
        pool.close().await;
    } else {
        let pool =
            sqlx::SqlitePool::connect(&format!("sqlite://{}", data.join("sisyphus.db").display()))
                .await
                .unwrap();
        seed!(pool);
        pool.close().await;
    }
    (artifact, archive)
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
        .env("SISYPHUS_RETENTION_DAYS", "1")
        .env("SISYPHUS_LOG_RETENTION_DAYS", "1")
        .env("SISYPHUS_ORPHAN_GRACE_MINUTES", "999")
        .env("SISYPHUS_POLL_INTERVAL_MINUTES", "999")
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
        serde_json::json!({
            "registration_enabled":true,"metrics_auth":false,
            "runtime": {"orphan_grace_minutes":10,"poll_interval_minutes":5,
                "retention_days":30,"log_retention_days":30}
        })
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
    assert_eq!(
        first_tokens[0].len(),
        43,
        "at least 256 random bits in base62"
    );
    assert!(
        first_tokens[0]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric())
    );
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
