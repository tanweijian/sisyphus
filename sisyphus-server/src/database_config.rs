//! Relational backend selection and PostgreSQL connection settings.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::config::{CONFIG_FILE_NAME, ConfigError};

/// A new installation has no backend until Setup commits a choice.
#[derive(Clone, PartialEq, Eq)]
pub enum DatabaseConfig {
    /// New data directory; only the Setup service may run.
    Unselected,
    /// Embedded database, including an upgraded legacy installation.
    Sqlite,
    /// External PostgreSQL database.
    Postgres(PostgresSettings),
}

impl std::fmt::Debug for DatabaseConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unselected => f.write_str("Unselected"),
            Self::Sqlite => f.write_str("Sqlite"),
            Self::Postgres(settings) => f.debug_tuple("Postgres").field(settings).finish(),
        }
    }
}

/// TLS is verified by default. Disabling it requires an explicit choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostgresTls {
    /// Verify the server certificate and hostname.
    VerifyFull,
    /// No TLS, for a deliberately trusted private transport.
    Disable,
}

/// Effective PostgreSQL connection configuration.
#[derive(Clone, PartialEq, Eq)]
pub struct PostgresSettings {
    /// DNS name or IP address.
    pub host: String,
    /// TCP port.
    pub port: u16,
    /// Pre-created database.
    pub database: String,
    /// Dedicated application account.
    pub username: String,
    /// Account password. Never rendered in API or Debug output.
    pub password: String,
    /// TLS policy.
    pub tls: PostgresTls,
    /// Optional trusted root certificate file.
    pub ca_path: Option<PathBuf>,
}

impl std::fmt::Debug for PostgresSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostgresSettings")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("database", &self.database)
            .field("username", &self.username)
            .field("password", &"***")
            .field("tls", &self.tls)
            .field("ca_path", &self.ca_path)
            .finish()
    }
}

/// The config.toml `[database]` section.
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatabaseFile {
    /// `sqlite` or `postgresql`.
    pub backend: Option<String>,
    /// PostgreSQL fields.
    #[serde(default)]
    pub postgres: PostgresFile,
}

/// The config.toml `[database.postgres]` section.
#[derive(Default, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostgresFile {
    /// Database host.
    pub host: Option<String>,
    /// Database port.
    pub port: Option<u16>,
    /// Database name.
    pub database: Option<String>,
    /// Application account.
    pub username: Option<String>,
    /// Application password.
    pub password: Option<String>,
    /// `verify-full` (default) or `disable`.
    pub tls: Option<String>,
    /// Optional trusted CA path.
    pub ca_path: Option<PathBuf>,
}

impl std::fmt::Debug for PostgresFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostgresFile")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("database", &self.database)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .field("tls", &self.tls)
            .field("ca_path", &self.ca_path)
            .finish()
    }
}

/// CLI and environment override layer for relational database settings.
#[derive(Default, Clone, PartialEq, Eq)]
pub struct DatabaseOverrides {
    /// Backend name.
    pub backend: Option<String>,
    /// PostgreSQL host.
    pub host: Option<String>,
    /// PostgreSQL port as text.
    pub port: Option<String>,
    /// PostgreSQL database name.
    pub database: Option<String>,
    /// PostgreSQL account name.
    pub username: Option<String>,
    /// PostgreSQL password.
    pub password: Option<String>,
    /// PostgreSQL TLS mode.
    pub tls: Option<String>,
    /// PostgreSQL CA path.
    pub ca_path: Option<String>,
}

impl std::fmt::Debug for DatabaseOverrides {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DatabaseOverrides")
            .field("backend", &self.backend)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("database", &self.database)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .field("tls", &self.tls)
            .field("ca_path", &self.ca_path)
            .finish()
    }
}

impl DatabaseOverrides {
    /// Read the environment layer once at startup.
    pub fn from_env() -> Self {
        let get = |name: &str| std::env::var(name).ok().filter(|s| !s.trim().is_empty());
        Self {
            backend: get("SISYPHUS_DATABASE_BACKEND"),
            host: get("SISYPHUS_POSTGRES_HOST"),
            port: get("SISYPHUS_POSTGRES_PORT"),
            database: get("SISYPHUS_POSTGRES_DATABASE"),
            username: get("SISYPHUS_POSTGRES_USERNAME"),
            password: get("SISYPHUS_POSTGRES_PASSWORD"),
            tls: get("SISYPHUS_POSTGRES_TLS"),
            ca_path: get("SISYPHUS_POSTGRES_CA_PATH"),
        }
    }
}

/// Resolve backend choice with the normal CLI > env > file precedence.
pub fn merge(
    data_dir: &Path,
    cli: &DatabaseOverrides,
    env: &DatabaseOverrides,
    file: &DatabaseFile,
) -> Result<DatabaseConfig, ConfigError> {
    let pick = |cli: &Option<String>, env: &Option<String>, file: Option<&str>| {
        cli.as_deref()
            .or(env.as_deref())
            .or(file)
            .map(str::to_owned)
    };
    let legacy_sqlite = data_dir.join(crate::config::DB_FILE_NAME).is_file();
    let postgres_identity = data_dir.join("installation.id").is_file();
    let backend = pick(&cli.backend, &env.backend, file.backend.as_deref());
    if postgres_identity && backend.as_deref() != Some("postgresql") {
        return Err(ConfigError::InvalidDatabase(
            "已有 PostgreSQL 安装不能切换到 SQLite".into(),
        ));
    }
    match backend.as_deref() {
        None => return Ok(DatabaseConfig::Unselected),
        Some("sqlite") => return Ok(DatabaseConfig::Sqlite),
        Some("postgresql") => {}
        _ => {
            return Err(ConfigError::InvalidDatabase(
                "backend 须为 sqlite 或 postgresql".into(),
            ));
        }
    }
    if legacy_sqlite {
        return Err(ConfigError::InvalidDatabase(
            "检测到已有 SQLite 数据；需要显式数据迁移，拒绝切换为 PostgreSQL".into(),
        ));
    }
    let pg = &file.postgres;
    let host = pick(&cli.host, &env.host, pg.host.as_deref()).filter(|s| !s.trim().is_empty());
    let database =
        pick(&cli.database, &env.database, pg.database.as_deref()).filter(|s| !s.trim().is_empty());
    let username =
        pick(&cli.username, &env.username, pg.username.as_deref()).filter(|s| !s.trim().is_empty());
    let password =
        pick(&cli.password, &env.password, pg.password.as_deref()).filter(|s| !s.trim().is_empty());
    if host.is_none() || database.is_none() || username.is_none() || password.is_none() {
        if postgres_identity {
            return Err(ConfigError::InvalidDatabase(
                "已初始化的 PostgreSQL 安装缺少连接字段".into(),
            ));
        }
        return Ok(DatabaseConfig::Unselected);
    }
    let (host, database, username, password) = (
        host.unwrap(),
        database.unwrap(),
        username.unwrap(),
        password.unwrap(),
    );
    let port = match pick(&cli.port, &env.port, None) {
        Some(value) => value
            .parse::<u16>()
            .map_err(|_| ConfigError::InvalidDatabase("postgres.port 非法".into()))?,
        None => pg.port.unwrap_or(5432),
    };
    if port == 0 {
        return Err(ConfigError::InvalidDatabase(
            "postgres.port 须大于零".into(),
        ));
    }
    let tls = match pick(&cli.tls, &env.tls, pg.tls.as_deref()).as_deref() {
        None | Some("verify-full") => PostgresTls::VerifyFull,
        Some("disable") => PostgresTls::Disable,
        _ => {
            return Err(ConfigError::InvalidDatabase(
                "postgres.tls 须为 verify-full 或 disable".into(),
            ));
        }
    };
    let ca_path = pick(
        &cli.ca_path,
        &env.ca_path,
        pg.ca_path.as_ref().and_then(|p| p.to_str()),
    )
    .filter(|s| !s.trim().is_empty())
    .map(PathBuf::from)
    .map(|p| if p.is_absolute() { p } else { data_dir.join(p) });
    Ok(DatabaseConfig::Postgres(PostgresSettings {
        host,
        port,
        database,
        username,
        password,
        tls,
        ca_path,
    }))
}

/// Save only the Setup-owned backend settings without copying higher-priority overrides.
pub fn persist(
    path: &Path,
    choice: &DatabaseConfig,
    cli: &DatabaseOverrides,
    env: &DatabaseOverrides,
) -> Result<(), ConfigError> {
    if matches!(choice, DatabaseConfig::Sqlite) && (cli.backend.is_some() || env.backend.is_some())
    {
        return Ok(());
    }
    let mut doc = if path.is_file() {
        toml::from_str::<toml::Value>(&std::fs::read_to_string(path)?)
            .map_err(|e| ConfigError::InvalidToml(e.to_string()))?
    } else {
        toml::Value::Table(toml::map::Map::new())
    };
    let root = doc
        .as_table_mut()
        .ok_or_else(|| ConfigError::InvalidToml("config.toml 根必须是表".into()))?;
    let db = root
        .entry("database")
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
        .as_table_mut()
        .ok_or_else(|| ConfigError::InvalidToml("[database] 必须是表".into()))?;
    match choice {
        DatabaseConfig::Unselected => {
            return Err(ConfigError::InvalidDatabase("未选择数据库后端".into()));
        }
        DatabaseConfig::Sqlite => {
            db.insert("backend".into(), toml::Value::String("sqlite".into()));
        }
        DatabaseConfig::Postgres(pg) => {
            if cli.backend.is_none() && env.backend.is_none() {
                db.insert("backend".into(), toml::Value::String("postgresql".into()));
            }
            let target = db
                .entry("postgres")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
                .as_table_mut()
                .ok_or_else(|| ConfigError::InvalidToml("[database.postgres] 必须是表".into()))?;
            for (key, value, overridden) in [
                ("host", &pg.host, cli.host.is_some() || env.host.is_some()),
                (
                    "database",
                    &pg.database,
                    cli.database.is_some() || env.database.is_some(),
                ),
                (
                    "username",
                    &pg.username,
                    cli.username.is_some() || env.username.is_some(),
                ),
                (
                    "password",
                    &pg.password,
                    cli.password.is_some() || env.password.is_some(),
                ),
            ] {
                if !overridden {
                    target.insert(key.into(), toml::Value::String(value.clone()));
                }
            }
            if cli.port.is_none() && env.port.is_none() {
                target.insert("port".into(), toml::Value::Integer(pg.port.into()));
            }
            if cli.tls.is_none() && env.tls.is_none() {
                target.insert(
                    "tls".into(),
                    toml::Value::String(
                        match pg.tls {
                            PostgresTls::VerifyFull => "verify-full",
                            PostgresTls::Disable => "disable",
                        }
                        .into(),
                    ),
                );
            }
            if cli.ca_path.is_none() && env.ca_path.is_none() {
                if let Some(path) = &pg.ca_path {
                    target.insert(
                        "ca_path".into(),
                        toml::Value::String(path.display().to_string()),
                    );
                } else {
                    target.remove("ca_path");
                }
            }
        }
    }
    let text = toml::to_string_pretty(&doc).map_err(|e| ConfigError::InvalidToml(e.to_string()))?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let mut opened = None;
    for attempt in 0..8 {
        let temp = parent.join(format!(
            ".{CONFIG_FILE_NAME}.db-{}-{nonce}-{attempt}",
            std::process::id()
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
        {
            Ok(file) => {
                opened = Some((temp, file));
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(ConfigError::Io(error)),
        }
    }
    let (temp, mut file) = opened.ok_or_else(|| {
        ConfigError::Io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "无法分配数据库配置临时文件",
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(windows)]
    restrict_file(&temp)?;
    use std::io::Write;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    drop(file);
    let result = crate::config::atomic_replace_config(&temp, path);
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result.map_err(ConfigError::Io)
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn restrict_file(path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
        },
        Security::{
            DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, SetFileSecurityW,
        },
    };

    // Protected DACL: only the file owner, SYSTEM and Administrators can read
    // the database password. The temporary file carries this ACL through rename.
    let sddl: Vec<u16> = "D:P(A;;FA;;;OW)(A;;FA;;;SY)(A;;FA;;;BA)"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut descriptor = std::ptr::null_mut();
    let converted = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    };
    if converted == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let applied = unsafe {
        SetFileSecurityW(
            name.as_ptr(),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor,
        )
    };
    unsafe {
        LocalFree(descriptor as _);
    }
    if applied == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(crate) fn write_private_file_new(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(windows)]
    restrict_file(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unselected_installation_does_not_infer_readiness_from_a_sqlite_file() {
        let dir = crate::test_tempdir::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir");
        let empty = DatabaseOverrides::default();
        assert_eq!(
            merge(dir.path(), &empty, &empty, &DatabaseFile::default()).expect("fresh"),
            DatabaseConfig::Unselected
        );
        std::fs::write(dir.path().join(crate::config::DB_FILE_NAME), b"legacy")
            .expect("legacy file");
        assert_eq!(
            merge(dir.path(), &empty, &empty, &DatabaseFile::default()).expect("legacy"),
            DatabaseConfig::Unselected
        );
        let postgres = DatabaseFile {
            backend: Some("postgresql".into()),
            ..DatabaseFile::default()
        };
        assert!(merge(dir.path(), &empty, &empty, &postgres).is_err());
    }

    #[test]
    fn postgres_defaults_to_full_tls_verification_and_redacts_password() {
        let dir = crate::test_tempdir::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir");
        let file = DatabaseFile {
            backend: Some("postgresql".into()),
            postgres: PostgresFile {
                host: Some("db.example.test".into()),
                database: Some("sisyphus".into()),
                username: Some("app".into()),
                password: Some("very-secret".into()),
                ..PostgresFile::default()
            },
        };
        let empty = DatabaseOverrides::default();
        let DatabaseConfig::Postgres(settings) =
            merge(dir.path(), &empty, &empty, &file).expect("postgres")
        else {
            panic!("expected PostgreSQL")
        };
        assert_eq!(settings.tls, PostgresTls::VerifyFull);
        assert_eq!(settings.port, 5432);
        assert!(!format!("{settings:?}").contains("very-secret"));
    }

    #[test]
    fn configured_postgres_identity_cannot_switch_to_sqlite() {
        let dir = crate::test_tempdir::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir");
        std::fs::write(dir.path().join("installation.id"), b"identity").expect("identity");
        let empty = DatabaseOverrides::default();
        let sqlite = DatabaseFile {
            backend: Some("sqlite".into()),
            ..DatabaseFile::default()
        };
        assert!(merge(dir.path(), &empty, &empty, &sqlite).is_err());
    }

    #[test]
    fn partial_postgres_override_waits_for_setup_but_not_after_installation() {
        let dir = crate::test_tempdir::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir");
        let cli = DatabaseOverrides {
            backend: Some("postgresql".into()),
            host: Some("db.example.test".into()),
            ..DatabaseOverrides::default()
        };
        let empty = DatabaseOverrides::default();
        assert_eq!(
            merge(dir.path(), &cli, &empty, &DatabaseFile::default()).unwrap(),
            DatabaseConfig::Unselected
        );
        std::fs::write(dir.path().join("installation.id"), b"identity").unwrap();
        assert!(merge(dir.path(), &cli, &empty, &DatabaseFile::default()).is_err());
    }

    #[test]
    fn persist_does_not_copy_cli_or_environment_secrets() {
        let dir = crate::test_tempdir::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir");
        let path = dir.path().join(CONFIG_FILE_NAME);
        let settings = PostgresSettings {
            host: "db.example.test".into(),
            port: 5432,
            database: "sisyphus".into(),
            username: "app".into(),
            password: "env-secret".into(),
            tls: PostgresTls::VerifyFull,
            ca_path: None,
        };
        let env = DatabaseOverrides {
            password: Some("env-secret".into()),
            ..DatabaseOverrides::default()
        };
        persist(
            &path,
            &DatabaseConfig::Postgres(settings),
            &DatabaseOverrides::default(),
            &env,
        )
        .unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        assert!(!text.contains("env-secret"));
        assert!(text.contains("backend = \"postgresql\""));
    }
}
