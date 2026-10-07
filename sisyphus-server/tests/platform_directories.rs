//! Directory contracts through the actual Server process and its Setup HTTP API.

#[path = "common/tempdir.rs"]
mod test_tempdir;

use std::{
    io::{BufRead, BufReader},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct Server {
    child: Child,
    address: std::net::SocketAddr,
    stderr: Option<std::thread::JoinHandle<String>>,
    token: std::sync::mpsc::Receiver<String>,
}

impl Server {
    fn command(root: &Path, cwd: &Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sisyphus-server"));
        command.current_dir(cwd);
        // Never inherit the real user's application locations or startup overrides.
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("SISYPHUS_") {
                command.env_remove(name);
            }
        }
        command
            .env("HOME", root.join("home"))
            .env("LOCALAPPDATA", root.join("local"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env("RUST_LOG", "warn")
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        command
    }

    fn start(mut command: Command) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let mut child = command
            .args([
                "--rest-addr",
                &address.to_string(),
                "--grpc-addr",
                "127.0.0.1:0",
            ])
            .spawn()
            .expect("start Server");
        let pipe = child.stderr.take().unwrap();
        let (sender, token) = std::sync::mpsc::channel();
        let stderr = Some(std::thread::spawn(move || {
            let mut text = String::new();
            for line in BufReader::new(pipe).lines() {
                let line = line.unwrap();
                if let Some(token) = line.strip_prefix("Sisyphus Setup Token (本次启动有效): ")
                {
                    sender.send(token.to_owned()).ok();
                }
                text.push_str(&line);
                text.push('\n');
            }
            text
        }));
        let mut server = Self {
            child,
            address,
            stderr,
            token,
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_ok() {
                return server;
            }
            assert!(
                server.child.try_wait().unwrap().is_none(),
                "Server exited: {}",
                server.output()
            );
            assert!(Instant::now() < deadline, "Server did not listen");
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn output(&mut self) -> String {
        self.child.kill().ok();
        self.child.wait().unwrap();
        self.stderr.take().unwrap().join().unwrap()
    }

    async fn setup_cookie(&self, client: &reqwest::Client) -> String {
        let token = self.token.recv_timeout(Duration::from_secs(5)).unwrap();
        let response = client
            .post(format!("http://{}/api/v1/auth/setup/verify", self.address))
            .header("sec-fetch-site", "same-origin")
            .header("content-type", "application/json")
            .body(serde_json::json!({"token": token}).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::NO_CONTENT);
        response.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
        if let Some(reader) = self.stderr.take() {
            reader.join().ok();
        }
    }
}

fn root() -> test_tempdir::TempDir {
    // A dedicated repo-local root also permits native Linux permission checks
    // when the checkout itself is on a Windows filesystem (e.g. WSL drvfs).
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/.directory-test-temp");
    std::fs::create_dir_all(&root).unwrap();
    test_tempdir::tempdir_in(root).unwrap()
}

fn default_dirs(root: &Path) -> (PathBuf, PathBuf) {
    if cfg!(windows) {
        (
            root.join("local/sisyphus/config"),
            root.join("local/sisyphus/data"),
        )
    } else {
        (
            root.join("home/.config/sisyphus"),
            root.join("home/.local/share/sisyphus"),
        )
    }
}

#[test]
fn default_instance_survives_a_change_of_working_directory() {
    let dir = root();
    let (config, data) = default_dirs(dir.path());
    let first_cwd = dir.path().join("first");
    let second_cwd = dir.path().join("second");
    std::fs::create_dir(&first_cwd).unwrap();
    std::fs::create_dir(&second_cwd).unwrap();
    let first = Server::start({
        let mut command = Server::command(dir.path(), &first_cwd);
        command
            .env("SISYPHUS_DATABASE_BACKEND", "sqlite")
            .env("SISYPHUS_CONFIG_DIR", "")
            .env("SISYPHUS_DATA_DIR", "  ");
        command
    });
    assert!(
        config.join("config.toml").is_file(),
        "startup config belongs in platform config directory"
    );
    assert!(data.join("master.key").is_file());
    let key = std::fs::read(data.join("master.key")).unwrap();
    drop(first);
    let _second = Server::start(Server::command(dir.path(), &second_cwd));
    assert_eq!(std::fs::read(data.join("master.key")).unwrap(), key);
    assert!(!first_cwd.join("data").exists());
    assert!(!second_cwd.join("data").exists());
    assert!(!data.join("config.toml").exists());
}

#[cfg(windows)]
#[test]
fn private_configuration_files_allow_repeated_server_restarts() {
    let dir = root();
    let (config, _) = default_dirs(dir.path());
    for _ in 0..100 {
        let server = Server::start(Server::command(dir.path(), dir.path()));
        assert!(config.join("config.toml").is_file());
        drop(server);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_reports_independent_directories_and_saves_database_choice_to_config() {
    let dir = root();
    let config = std::path::absolute(dir.path().join("configuration")).unwrap();
    let data = std::path::absolute(dir.path().join("persistent")).unwrap();
    let mut command = Server::command(dir.path(), dir.path());
    command
        .env("SISYPHUS_CONFIG_DIR", &config)
        .env("SISYPHUS_DATA_DIR", &data);
    let server = Server::start(command);
    rustls::crypto::ring::default_provider()
        .install_default()
        .ok();
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let cookie = server.setup_cookie(&client).await;
    let response = client
        .get(format!(
            "http://{}/api/v1/auth/setup/config",
            server.address
        ))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let response: serde_json::Value = serde_json::from_str(&response).unwrap();
    assert_eq!(
        response["config_dir"]["value"],
        config.display().to_string()
    );
    assert_eq!(response["config_dir"]["source"], "environment");
    assert_eq!(response["config_dir"]["editable"], false);
    assert_eq!(response["data_dir"]["value"], data.display().to_string());
    let prepare = client
        .post(format!(
            "http://{}/api/v1/auth/setup/database",
            server.address
        ))
        .header("cookie", &cookie)
        .header("sec-fetch-site", "same-origin")
        .header("content-type", "application/json")
        .body(r#"{"database_backend":"sqlite"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(prepare.status(), reqwest::StatusCode::OK);
    let ready: serde_json::Value = serde_json::from_str(&prepare.text().await.unwrap()).unwrap();
    assert_eq!(ready["state"], "database_ready");
    assert!(
        std::fs::read_to_string(config.join("config.toml"))
            .unwrap()
            .contains("backend = \"sqlite\"")
    );
    let complete = client
        .post(format!("http://{}/api/v1/auth/setup/complete", server.address))
        .header("cookie", &cookie).header("sec-fetch-site", "same-origin")
        .header("content-type", "application/json").body(serde_json::json!({"username":"owner", "password":"owner-password", "database_backend":"sqlite"}).to_string())
        .send().await.unwrap();
    assert_eq!(
        complete.status(),
        reqwest::StatusCode::CREATED,
        "{}",
        complete.text().await.unwrap()
    );
    drop(server);
    let saved = std::fs::read_to_string(config.join("config.toml")).unwrap();
    assert!(saved.contains("backend = \"sqlite\""));
    assert!(data.join("sisyphus.db").is_file());
    assert!(!data.join("config.toml").exists());
    assert!(!config.join("master.key").exists());
    assert!(!config.join("sisyphus.db").exists());
    let _restarted = Server::start({
        let mut command = Server::command(dir.path(), dir.path());
        command
            .env("SISYPHUS_CONFIG_DIR", &config)
            .env("SISYPHUS_DATA_DIR", &data);
        command
    });
    assert!(data.join("master.key").is_file());
}

#[test]
fn cli_and_environment_overrides_are_independent_and_relative_to_startup_cwd() {
    let dir = root();
    let cwd = dir.path().join("work");
    std::fs::create_dir(&cwd).unwrap();
    let (default_config, default_data) = default_dirs(dir.path());
    // Override only configuration; the data directory still uses its platform default.
    let mut command = Server::command(dir.path(), &cwd);
    command.env("SISYPHUS_CONFIG_DIR", "env-config");
    let server = Server::start(command);
    assert!(cwd.join("env-config/config.toml").is_file());
    assert!(default_data.join("server.lock").is_file());
    assert!(!default_config.exists());
    drop(server);

    // Override only data; blank configuration overrides remain eligible for defaults.
    let mut command = Server::command(dir.path(), &cwd);
    command
        .env("SISYPHUS_CONFIG_DIR", "  ")
        .env("SISYPHUS_DATA_DIR", "env-data");
    let server = Server::start(command);
    assert!(default_config.join("config.toml").is_file());
    assert!(cwd.join("env-data/server.lock").is_file());
    drop(server);

    // Explicit CLI overrides win independently over both environment paths.
    let config = cwd.join("cli-config");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("config.toml"),
        "[database]\nbackend = 'sqlite'\n[auth]\nmaster_key_path = 'keys/selected.key'\n",
    )
    .unwrap();
    let mut command = Server::command(dir.path(), &cwd);
    command
        .env("SISYPHUS_CONFIG_DIR", "ignored-config")
        .env("SISYPHUS_DATA_DIR", "ignored-data")
        .args(["--config-dir", "cli-config", "--data-dir", "cli-data"]);
    let _server = Server::start(command);
    assert!(cwd.join("cli-data/keys/selected.key").is_file());
    assert!(cwd.join("cli-data/sisyphus.db").is_file());
    assert!(cwd.join("cli-data/backups").is_dir());
    assert!(cwd.join("cli-data/artifacts").is_dir());
    assert!(!cwd.join("ignored-config").exists());
    assert!(!cwd.join("ignored-data").exists());
    assert!(!cwd.join("cli-data/config.toml").exists());
}

fn failure(mut command: Command) -> String {
    command.args(["--rest-addr", "127.0.0.1:0", "--grpc-addr", "127.0.0.1:0"]);
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    child.kill().ok();
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(2),
        "startup must reject invalid locations"
    );
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn invalid_locations_fail_without_a_working_directory_fallback() {
    let dir = root();
    let blocked = dir.path().join("not-a-directory");
    std::fs::write(&blocked, "file").unwrap();
    for flag in ["--config-dir", "--data-dir"] {
        let mut command = Server::command(dir.path(), dir.path());
        command.arg(flag).arg(&blocked);
        let error = failure(command);
        assert!(
            error.contains("not-a-directory"),
            "path must be included: {error}"
        );
        let mut command = Server::command(dir.path(), dir.path());
        command.args([flag, ""]);
        let error = failure(command);
        assert!(
            error.contains(flag),
            "empty CLI value must identify its flag: {error}"
        );
    }
    let mut command = Server::command(dir.path(), dir.path());
    command.env_remove(if cfg!(windows) {
        "LOCALAPPDATA"
    } else {
        "HOME"
    });
    assert!(failure(command).contains("未设置或为空"));
    let mut command = Server::command(dir.path(), dir.path());
    command.env(
        if cfg!(windows) {
            "LOCALAPPDATA"
        } else {
            "XDG_CONFIG_HOME"
        },
        "relative-user-location",
    );
    assert!(failure(command).contains("必须是绝对路径"));
    assert!(!dir.path().join("data").exists());
}

#[cfg(not(windows))]
#[test]
fn xdg_locations_and_empty_variables_use_the_documented_linux_defaults() {
    let dir = root();
    let mut command = Server::command(dir.path(), dir.path());
    command
        .env("XDG_CONFIG_HOME", dir.path().join("xdg-config"))
        .env("XDG_DATA_HOME", dir.path().join("xdg-data"));
    let server = Server::start(command);
    assert!(dir.path().join("xdg-config/sisyphus/config.toml").is_file());
    assert!(dir.path().join("xdg-data/sisyphus/server.lock").is_file());
    drop(server);
    let mut command = Server::command(dir.path(), dir.path());
    command
        .env("XDG_CONFIG_HOME", "")
        .env("XDG_DATA_HOME", "")
        .env("SISYPHUS_CONFIG_DIR", "")
        .env("SISYPHUS_DATA_DIR", "");
    let _server = Server::start(command);
    let (config, data) = default_dirs(dir.path());
    assert!(config.join("config.toml").is_file());
    assert!(data.join("server.lock").is_file());
}

struct DeniedDirectory {
    path: PathBuf,
    #[cfg(unix)]
    permissions: std::fs::Permissions,
    #[cfg(windows)]
    sid: String,
}

impl DeniedDirectory {
    fn new(path: PathBuf) -> Self {
        std::fs::create_dir(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let permissions = std::fs::metadata(&path).unwrap().permissions();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o500)).unwrap();
            Self { path, permissions }
        }
        #[cfg(windows)]
        {
            let identity = Command::new("whoami")
                .args(["/user", "/fo", "csv", "/nh"])
                .output()
                .unwrap();
            assert!(identity.status.success());
            let sid = String::from_utf8(identity.stdout)
                .unwrap()
                .trim()
                .rsplit(',')
                .next()
                .unwrap()
                .trim_matches('"')
                .to_owned();
            let permission = format!("*{sid}:(OI)(CI)(W,D)");
            let output = Command::new("icacls")
                .arg(&path)
                .arg("/deny")
                .arg(permission)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            Self { path, sid }
        }
    }
}

impl Drop for DeniedDirectory {
    fn drop(&mut self) {
        #[cfg(unix)]
        std::fs::set_permissions(&self.path, self.permissions.clone()).unwrap();
        #[cfg(windows)]
        {
            let output = Command::new("icacls")
                .arg(&self.path)
                .arg("/remove:d")
                .arg(format!("*{}", self.sid))
                .output()
                .unwrap();
            assert!(output.status.success(), "restore directory ACL");
        }
    }
}

#[test]
fn unwritable_configuration_and_data_directories_fail_before_serving() {
    let dir = root();
    for (index, flag) in ["--config-dir", "--data-dir"].into_iter().enumerate() {
        let denied = DeniedDirectory::new(dir.path().join(format!("denied-{index}")));
        let mut command = Server::command(dir.path(), dir.path());
        command.arg(flag).arg(&denied.path);
        let error = failure(command);
        assert!(
            error.contains(&format!("denied-{index}")),
            "error includes actual denied path: {error}"
        );
        assert!(!dir.path().join("data").exists());
    }
}
