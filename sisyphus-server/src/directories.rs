//! Locate and validate Server directories before loading startup configuration.

use std::path::{Path, PathBuf};

use crate::config::{ConfigError, ConfigSource};

/// Independently located startup configuration and persistent instance data.
pub struct Directories {
    /// Startup config.toml directory.
    pub config: PathBuf,
    /// Local persistent instance directory.
    pub data: PathBuf,
    /// Source of the configuration directory.
    pub config_source: ConfigSource,
    /// Source of the data directory.
    pub data_source: ConfigSource,
}

impl Directories {
    /// CLI wins over nonempty SISYPHUS_*_DIR; defaults use platform user locations.
    /// Explicit relative paths are resolved against the startup working directory.
    pub fn resolve(config: Option<PathBuf>, data: Option<PathBuf>) -> Result<Self, ConfigError> {
        let (config, config_source) = locate(config, "SISYPHUS_CONFIG_DIR", Kind::Config)?;
        let (data, data_source) = locate(data, "SISYPHUS_DATA_DIR", Kind::Data)?;
        Ok(Self {
            config,
            data,
            config_source,
            data_source,
        })
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Config,
    Data,
}

fn nonempty_env(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).filter(|value| !value.to_string_lossy().trim().is_empty())
}

fn locate(
    cli: Option<PathBuf>,
    env: &str,
    kind: Kind,
) -> Result<(PathBuf, ConfigSource), ConfigError> {
    let (path, source) = if let Some(path) = cli {
        if path.as_os_str().is_empty() {
            return Err(ConfigError::InvalidDirectory(format!(
                "{env} 对应的 CLI 目录不能为空"
            )));
        }
        (path, ConfigSource::Cli)
    } else if let Some(path) = nonempty_env(env) {
        (PathBuf::from(path), ConfigSource::Environment)
    } else {
        (platform_default(kind)?, ConfigSource::Default)
    };
    let path = std::path::absolute(&path).map_err(|error| directory_error(&path, "定位", error))?;
    Ok((path, source))
}

fn user_location(name: &str) -> Result<PathBuf, ConfigError> {
    let path = nonempty_env(name).map(PathBuf::from).ok_or_else(|| {
        ConfigError::InvalidDirectory(format!(
            "无法定位用户目录：{name} 未设置或为空；请显式指定目录"
        ))
    })?;
    if !path.is_absolute() {
        return Err(ConfigError::InvalidDirectory(format!(
            "用户目录 {name} 必须是绝对路径：{}",
            path.display()
        )));
    }
    Ok(path)
}

#[cfg(windows)]
fn platform_default(kind: Kind) -> Result<PathBuf, ConfigError> {
    Ok(user_location("LOCALAPPDATA")?
        .join("sisyphus")
        .join(match kind {
            Kind::Config => "config",
            Kind::Data => "data",
        }))
}

#[cfg(not(windows))]
fn platform_default(kind: Kind) -> Result<PathBuf, ConfigError> {
    let (xdg, fallback) = match kind {
        Kind::Config => ("XDG_CONFIG_HOME", ".config"),
        Kind::Data => ("XDG_DATA_HOME", ".local/share"),
    };
    let base = if nonempty_env(xdg).is_some() {
        user_location(xdg)?
    } else {
        user_location("HOME")?.join(fallback)
    };
    Ok(base.join("sisyphus"))
}

pub(crate) fn directory_error(path: &Path, operation: &str, error: std::io::Error) -> ConfigError {
    ConfigError::InvalidDirectory(format!("{operation} {} 失败：{error}", path.display()))
}

/// Probe creation, replacement and removal, including for existing directories.
/// Setup later requires these permissions for atomic connection-parameter saves.
pub(crate) fn prepare(path: &Path) -> Result<(), ConfigError> {
    let probe = || -> std::io::Result<()> {
        std::fs::create_dir_all(path)?;
        let nonce = rand_core::OsRng.next_u64();
        let first = path.join(format!(".sisyphus-write-{}-{nonce}", std::process::id()));
        let second = first.with_extension("replace");
        let result = (|| {
            crate::database_config::write_private_file_new(&first, b"")?;
            crate::database_config::write_private_file_new(&second, b"")?;
            crate::config::atomic_replace_config(&first, &second)?;
            std::fs::remove_file(&second)
        })();
        // Clean only the two uniquely created probes, including on a failed check.
        let _ = std::fs::remove_file(&first);
        let _ = std::fs::remove_file(&second);
        result
    };
    probe().map_err(|error| directory_error(path, "准备可写目录", error))
}

use rand_core::RngCore;
