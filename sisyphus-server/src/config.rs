//! Server 启动配置：CLI flag > `SISYPHUS_` 前缀环境变量 > config.toml > 内置默认
//! （ADR-0010）；日志级别与格式语义按 ADR-0019。

use std::path::{Path, PathBuf};

use crate::database_config::{DatabaseConfig, DatabaseFile, DatabaseOverrides};
use crate::directories::Directories;
use serde::Deserialize;
pub use sisyphus_storage::database::{BACKUPS_DIR, DB_FILE_NAME};
pub use sisyphus_storage::object_store::S3Config;
pub use sisyphus_store::artifacts::ARTIFACTS_DIR;
pub use sisyphus_store::execution::BuildDataBackend;
pub use sisyphus_store::maintenance::DEFAULT_RETENTION_DAYS;

/// REST API 监听地址默认值（ADR-0010：默认端口 8080）。
pub const DEFAULT_REST_ADDR: &str = "0.0.0.0:8080";
/// Agent gRPC 通道监听地址默认值（沿用 B1）。
pub const DEFAULT_GRPC_ADDR: &str = "127.0.0.1:50051";
/// 日志级别默认值（ADR-0019）。
pub const DEFAULT_LOG_LEVEL: &str = "info";
/// 日志格式默认值：stdout JSON（ADR-0019）。
pub const DEFAULT_LOG_FORMAT: &str = "json";
/// orphan 宽限默认值（分钟，ADR-0008：Agent 离线后运行中任务 unknown 宽限
/// 超时判失败；默认 10 分钟，数据库实例设置可修改）。
pub const DEFAULT_ORPHAN_GRACE_MINUTES: i64 = 10;
/// poll 触发器轮询节奏默认值（分钟，ADR-0016 票 #14 已定：项目级默认 5
/// 分钟）。新建 poll 触发器未显式给节奏时取此默认值，进触发器 spec；
/// 数据库实例设置可修改。
pub const DEFAULT_POLL_INTERVAL_MINUTES: i64 = 5;
/// 单文件产物默认上限（GiB，票 #124）。
pub const DEFAULT_ARTIFACT_SINGLE_FILE_LIMIT_GIB: u64 = 10;
/// 单任务一次发布的产物合计默认上限（GiB，票 #124）。
pub const DEFAULT_ARTIFACT_TASK_LIMIT_GIB: u64 = 20;
/// 切换 multipart 上传的默认阈值（MiB）。
pub const DEFAULT_S3_MULTIPART_THRESHOLD_MIB: u64 = 100;
/// multipart 上传默认分片大小（MiB）。
pub const DEFAULT_S3_MULTIPART_PART_SIZE_MIB: u64 = 64;
/// CopyObject 默认单次复制边界（MiB；S3 规范为 5 GiB）。
pub const DEFAULT_S3_COPY_OBJECT_LIMIT_MIB: u64 = 5 * 1024;
/// multipart copy 默认分片大小（MiB）。
pub const DEFAULT_S3_COPY_PART_SIZE_MIB: u64 = 512;

/// 合并后的产物传输限额与分段参数（统一使用字节）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtifactTransferLimits {
    /// 单文件字节上限。
    pub single_file_limit: u64,
    /// 单任务一次发布合计字节上限。
    pub task_limit: u64,
    /// multipart 上传阈值。
    pub multipart_threshold: u64,
    /// multipart 上传分片大小。
    pub multipart_part_size: u64,
    /// CopyObject 单次复制边界。
    pub copy_object_limit: u64,
    /// multipart copy 分片大小。
    pub copy_part_size: u64,
}

impl Default for ArtifactTransferLimits {
    fn default() -> Self {
        const MIB: u64 = 1024 * 1024;
        const GIB: u64 = 1024 * MIB;
        Self {
            single_file_limit: DEFAULT_ARTIFACT_SINGLE_FILE_LIMIT_GIB * GIB,
            task_limit: DEFAULT_ARTIFACT_TASK_LIMIT_GIB * GIB,
            multipart_threshold: DEFAULT_S3_MULTIPART_THRESHOLD_MIB * MIB,
            multipart_part_size: DEFAULT_S3_MULTIPART_PART_SIZE_MIB * MIB,
            copy_object_limit: DEFAULT_S3_COPY_OBJECT_LIMIT_MIB * MIB,
            copy_part_size: DEFAULT_S3_COPY_PART_SIZE_MIB * MIB,
        }
    }
}

impl From<ArtifactTransferLimits> for sisyphus_store::artifacts::publication::TransferPolicy {
    fn from(limits: ArtifactTransferLimits) -> Self {
        Self {
            multipart_threshold: limits.multipart_threshold,
            multipart_part_size: limits.multipart_part_size,
            copy_object_limit: limits.copy_object_limit,
            copy_part_size: limits.copy_part_size,
        }
    }
}

/// 配置目录内的启动配置文件名。
pub const CONFIG_FILE_NAME: &str = "config.toml";
/// 数据目录内的主密钥文件名（ADR-0015：默认落数据目录，路径可经 config
/// 改到独立卷；首启自动生成 32 字节随机文件）。
pub const MASTER_KEY_FILE_NAME: &str = "master.key";
/// 数据目录内的升级包存储子目录名（ADR-0017：管理员上传的 agent 发行包）。
pub const UPGRADE_PACKAGES_DIR: &str = "upgrade-packages";

/// Source of an effective startup setting shown during first-run Setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigSource {
    /// Explicit command-line argument.
    Cli,
    /// Nonempty environment variable.
    Environment,
    /// Persisted config.toml value.
    File,
    /// Built-in default (which may be relative to the data directory).
    Default,
}

impl ConfigSource {
    /// Stable API identifier for this source.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Environment => "environment",
            Self::File => "config_file",
            Self::Default => "default",
        }
    }
}

/// 数据目录内的静态资源本地覆盖子目录名（数据目录布局 ADR-0010；分层
/// 资产 ADR-0005，票 B2a-T5）：放入与内嵌产物同名的文件即压过内嵌版本；
/// 目录不存在即无覆盖。
pub const WEB_DIR: &str = "web";

/// 日志输出格式（ADR-0019：默认 stdout JSON，可切 pretty）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    /// JSON 行（Docker/收集器友好）。
    Json,
    /// pretty 行式（裸机人读）。
    Pretty,
}

/// Legacy alias for older callers. New code uses BuildDataBackend.
pub type LogArchiveBackend = BuildDataBackend;

/// 合并后的启动配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Selected relational backend, or no choice before first Setup.
    pub database: DatabaseConfig,
    /// Startup configuration directory, independently located before file loading.
    pub config_dir: PathBuf,
    /// Source of the startup configuration directory.
    pub config_dir_source: ConfigSource,
    /// Local persistent instance directory (ADR-0035).
    pub data_dir: PathBuf,
    /// Source of the startup data directory; set by the CLI entry point.
    pub data_dir_source: ConfigSource,
    /// REST API 监听地址。
    pub rest_addr: String,
    /// Agent gRPC 通道监听地址。
    pub grpc_addr: String,
    /// 日志级别（trace/debug/info/warn/error）。
    pub log_level: String,
    /// 日志输出格式。
    pub log_format: LogFormat,
    /// 主密钥文件路径（ADR-0015：默认数据目录内 `master.key`，可经 config
    /// 改到独立卷；首启自动生成、已有文件不重生成，票 B2b-T6）。
    pub master_key_path: PathBuf,
    /// Source of the configured master-key path (the default is data-dir relative).
    pub master_key_source: ConfigSource,
    /// 可选自托管 S3 兼容后端（ADR-0026：未配置时制品库入口不可用）。
    pub s3: Option<S3Config>,
    /// New builds pin this destination for both artifacts and log archives.
    pub build_data_backend: BuildDataBackend,
    /// 产物大文件传输限额与分段参数。
    pub artifact_transfer_limits: ArtifactTransferLimits,
    /// Startup override layers retained for Setup validation without re-reading the environment.
    pub setup_cli: Overrides,
    /// Environment settings captured at startup, including secret overrides.
    pub setup_env: Overrides,
}

/// 同一形态的覆盖层：CLI flag 与 `SISYPHUS_` 环境变量都归约为它。
#[derive(Default, Clone, PartialEq, Eq)]
pub struct Overrides {
    /// Relational database overrides.
    pub database: DatabaseOverrides,
    /// REST 监听地址覆盖。
    pub rest_addr: Option<String>,
    /// gRPC 监听地址覆盖。
    pub grpc_addr: Option<String>,
    /// 日志级别覆盖。
    pub log_level: Option<String>,
    /// 日志格式覆盖。
    pub log_format: Option<String>,
    /// 主密钥文件路径覆盖（文本形态；相对路径按相对数据目录解析）。
    pub master_key_path: Option<String>,
}

impl std::fmt::Debug for Overrides {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Overrides").finish_non_exhaustive()
    }
}

#[cfg(not(windows))]
pub(crate) fn atomic_replace_config(temp: &Path, destination: &Path) -> std::io::Result<()> {
    std::fs::rename(temp, destination)
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn atomic_replace_config(temp: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };

    let temp: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
    let destination: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    // MoveFileExW with REPLACE_EXISTING is the Windows atomic replacement
    // primitive; WRITE_THROUGH closes the durability gap after the rename.
    // Windows can briefly deny replacement while a private file is being
    // inspected. Retry the same atomic operation; never weaken the ACL or
    // replace it with delete+rename. Permanent permission failures still fail.
    for attempt in 0..=10 {
        let result = unsafe {
            MoveFileExW(
                temp.as_ptr(),
                destination.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if result != 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if attempt == 10 || !matches!(error.raw_os_error(), Some(5 | 32 | 33)) {
            return Err(error);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    unreachable!("last retry always returns")
}

/// config.toml 文件层。
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileConfig {
    /// `[database]` backend selection.
    #[serde(default)]
    pub database: DatabaseFile,
    /// `[server]` 段。
    #[serde(default)]
    pub server: ServerFile,
    /// `[log]` 段。
    #[serde(default)]
    pub log: LogFile,
    /// `[auth]` 段。
    #[serde(default)]
    pub auth: AuthFile,
    /// `[storage]` 段，仅保留部署级产物传输限额。
    #[serde(default)]
    pub storage: StorageFile,
}

/// `[server]` 段。
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerFile {
    /// REST API 监听地址。
    pub rest_addr: Option<String>,
    /// Agent gRPC 通道监听地址。
    pub grpc_addr: Option<String>,
}

/// `[log]` 段。
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogFile {
    /// 日志级别。
    pub level: Option<String>,
    /// 日志格式。
    pub format: Option<String>,
}

/// `[auth]` 段（票 B2b-T4 起有了认证相关文件配置；票 B2b-T6 增机密键）。
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthFile {
    /// 主密钥文件路径（相对路径按相对数据目录解析；默认数据目录内
    /// `master.key`，ADR-0015：可改到独立卷做运维纵深）。
    pub master_key_path: Option<PathBuf>,
}

/// `[storage]` 段（ADR-0026：可选对象存储后端）。
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageFile {
    /// 单文件产物上限（GiB）。
    pub artifact_single_file_limit_gib: Option<u64>,
    /// 单任务一次发布合计上限（GiB）。
    pub artifact_task_limit_gib: Option<u64>,
    /// multipart 上传阈值（MiB）。
    pub multipart_threshold_mib: Option<u64>,
    /// multipart 上传分片大小（MiB）。
    pub multipart_part_size_mib: Option<u64>,
    /// CopyObject 单次复制边界（MiB）。
    pub copy_object_limit_mib: Option<u64>,
    /// multipart copy 分片大小（MiB）。
    pub copy_part_size_mib: Option<u64>,
}

/// 配置加载/合并错误。
#[derive(Debug)]
pub enum ConfigError {
    /// Invalid relational database configuration.
    InvalidDatabase(String),
    /// config.toml 语法或字段非法。
    InvalidToml(String),
    /// 监听地址不是合法的 host:port。
    InvalidAddr(String),
    /// 日志级别/格式取值非法。
    InvalidLogValue(String),
    /// 布尔开关取值非法（期望 true/false）。
    InvalidBool(String),
    /// Directory location or permission check failed, with its path.
    InvalidDirectory(String),
    /// 数据目录或配置文件 IO 失败。
    Io(std::io::Error),
    /// 可选 S3 配置不完整或取值非法。
    InvalidS3(String),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::InvalidDatabase(e) => write!(f, "数据库配置非法：{e}"),
            ConfigError::InvalidToml(e) => write!(f, "config.toml 非法：{e}"),
            ConfigError::InvalidAddr(a) => write!(f, "监听地址非法：{a}"),
            ConfigError::InvalidLogValue(v) => write!(f, "日志取值非法：{v}"),
            ConfigError::InvalidBool(v) => {
                write!(f, "布尔取值非法：{v}（期望 true/false）")
            }
            ConfigError::InvalidDirectory(e) => write!(f, "目录错误：{e}"),
            ConfigError::Io(e) => write!(f, "配置 IO 失败：{e}"),
            ConfigError::InvalidS3(v) => write!(f, "S3 配置非法：{v}"),
        }
    }
}

impl std::error::Error for ConfigError {}

impl From<std::io::Error> for ConfigError {
    fn from(e: std::io::Error) -> Self {
        ConfigError::Io(e)
    }
}

/// 首次启动生成的带注释 config.toml 样例（ADR-0010）。
pub fn sample_toml() -> &'static str {
    r#"# sisyphus-server 配置文件（首次启动自动生成，修改后重启生效）
# 优先级：CLI flag > SISYPHUS_ 前缀环境变量 > 本文件 > 内置默认值。

# 新安装通过 Web Setup 选择 sqlite / postgresql；已初始化后不可切换类型。
# PostgreSQL 需预先创建数据库和拥有 public schema DDL 权限的专用应用账号。
# [database]
# backend = "postgresql"
# [database.postgres]
# host = "db.example.com"
# port = 5432
# database = "sisyphus"
# username = "sisyphus_app"
# password = "..."
# tls = "verify-full" # 默认；可用 ca_path 指定受信任 CA

[server]
# REST API 监听地址（默认 0.0.0.0:8080）
rest_addr = "0.0.0.0:8080"
# Agent gRPC 通道监听地址（默认 127.0.0.1:50051）
grpc_addr = "127.0.0.1:50051"

[log]
# 日志级别：trace / debug / info / warn / error（默认 info；RUST_LOG 若设置则整体胜出）
level = "info"
# 日志格式：json（默认，收集器友好）/ pretty（裸机人读）
format = "json"

[auth]
# 用户注册开关由管理页面保存到数据库，重启生效。
# 主密钥文件路径（默认 <data-dir>/master.key；首启自动生成 32 字节随机文件、已有不重生成。
# 防「DB 文件/备份单独泄露」的最后一环：可改到独立卷做运维纵深——数据目录整体失守
# （含密钥文件）无解。相对路径按相对数据目录解析，修改后重启生效）
# master_key_path = "/secure/volume/master.key"

# Agent 离线宽限、SCM 默认轮询周期和两类保留期由管理页面保存到数据库。

# metrics 鉴权由管理页面保存到数据库，默认启用，重启生效。

[storage]
# 产物部署级限额：单文件默认 10 GiB、单任务一次发布合计默认 20 GiB。
artifact_single_file_limit_gib = 10
artifact_task_limit_gib = 20
# 大文件传输参数：100 MiB 起 multipart 上传，64 MiB 分片；超过 S3 的
# 5 GiB CopyObject 边界后使用 512 MiB 分片做 multipart copy。
multipart_threshold_mib = 100
multipart_part_size_mib = 64
copy_object_limit_mib = 5120
copy_part_size_mib = 512
# S3 连接与共同构建后端由数据库保存，通过 Setup 高级设置或实例设置页面管理。
# 默认选择本地；管理保存后重启生效，首次 Setup 完成后直接生效。
"#
}

/// 解析 config.toml 文本（未知字段报错，防手误静默失效）。
pub fn parse_toml(text: &str) -> Result<FileConfig, ConfigError> {
    toml::from_str(text).map_err(|e| ConfigError::InvalidToml(e.to_string()))
}

impl Config {
    /// 从独立配置目录加载启动配置：确保目录布局、生成/读取 config.toml、
    /// 与环境变量及 CLI 覆盖层合并（ADR-0010）。环境变量层由调用方注入
    /// （生产路径传 [`Overrides::from_env`]，测试传空层保证封闭）。
    pub fn load(
        directories: Directories,
        cli: Overrides,
        env: Overrides,
    ) -> Result<Config, ConfigError> {
        crate::directories::prepare(&directories.config)?;
        crate::directories::prepare(&directories.data)?;
        // 数据目录布局（ADR-0010）：数据库文件落在根，产物/升级包/迁移备份各占子目录。
        for sub in [ARTIFACTS_DIR, UPGRADE_PACKAGES_DIR, BACKUPS_DIR] {
            let path = directories.data.join(sub);
            std::fs::create_dir_all(&path).map_err(|error| {
                crate::directories::directory_error(&path, "创建数据子目录", error)
            })?;
        }

        // config.toml：不存在则生成带注释样例并立即以生成值继续（ADR-0010）。
        let path = directories.config.join(CONFIG_FILE_NAME);
        let file = if path.is_file() {
            let contents = std::fs::read_to_string(&path).map_err(|error| {
                crate::directories::directory_error(&path, "读取启动配置", error)
            })?;
            parse_toml(&contents)?
        } else {
            crate::database_config::write_private_file_new(&path, sample_toml().as_bytes())
                .map_err(|error| {
                    crate::directories::directory_error(&path, "生成启动配置", error)
                })?;
            FileConfig::default()
        };

        merge(directories, &cli, &env, &file)
    }
}

impl Overrides {
    /// 读 `SISYPHUS_` 前缀环境变量层（ADR-0010；薄适配，语义在 merge 缝上测试）。
    pub fn from_env() -> Overrides {
        let get = |key: &str| std::env::var(key).ok().filter(|v| !v.trim().is_empty());
        Overrides {
            database: DatabaseOverrides::from_env(),
            rest_addr: get("SISYPHUS_REST_ADDR"),
            grpc_addr: get("SISYPHUS_GRPC_ADDR"),
            log_level: get("SISYPHUS_LOG_LEVEL"),
            log_format: get("SISYPHUS_LOG_FORMAT"),

            master_key_path: get("SISYPHUS_MASTER_KEY_PATH"),
        }
    }
}

/// 按「CLI > 环境变量 > 文件 > 内置默认」合并出启动配置。
pub fn merge(
    directories: Directories,
    cli: &Overrides,
    env: &Overrides,
    file: &FileConfig,
) -> Result<Config, ConfigError> {
    let Directories {
        config: config_dir,
        data: data_dir,
        config_source: config_dir_source,
        data_source: data_dir_source,
    } = directories;
    let pick = |cli: &Option<String>, env: &Option<String>, file: Option<&str>| -> Option<String> {
        cli.clone()
            .or_else(|| env.clone())
            .or_else(|| file.map(str::to_string))
    };

    let rest_addr = pick(
        &cli.rest_addr,
        &env.rest_addr,
        file.server.rest_addr.as_deref(),
    )
    .unwrap_or_else(|| DEFAULT_REST_ADDR.to_string());
    let grpc_addr = pick(
        &cli.grpc_addr,
        &env.grpc_addr,
        file.server.grpc_addr.as_deref(),
    )
    .unwrap_or_else(|| DEFAULT_GRPC_ADDR.to_string());
    let log_level = pick(&cli.log_level, &env.log_level, file.log.level.as_deref())
        .unwrap_or_else(|| DEFAULT_LOG_LEVEL.to_string());
    let log_format = pick(&cli.log_format, &env.log_format, file.log.format.as_deref())
        .unwrap_or_else(|| DEFAULT_LOG_FORMAT.to_string());

    // 主密钥文件路径：CLI > env > 文件 > 默认（数据目录内 master.key）。
    // CLI/env 层是文本，相对路径一律按相对数据目录解析（与文件层同为
    // 配置语义，覆盖层不引入第二套相对基准）。
    let master_key_source = if cli.master_key_path.is_some() {
        ConfigSource::Cli
    } else if env.master_key_path.is_some() {
        ConfigSource::Environment
    } else if file.auth.master_key_path.is_some() {
        ConfigSource::File
    } else {
        ConfigSource::Default
    };
    let master_key_path = match pick(&cli.master_key_path, &env.master_key_path, None) {
        Some(path) => resolve_master_key_path(&data_dir, &path),
        None => match &file.auth.master_key_path {
            Some(path) => resolve_master_key_path(&data_dir, &path.to_string_lossy()),
            None => data_dir.join(MASTER_KEY_FILE_NAME),
        },
    };

    let log_format = match log_format.as_str() {
        "json" => LogFormat::Json,
        "pretty" => LogFormat::Pretty,
        other => return Err(ConfigError::InvalidLogValue(other.to_string())),
    };

    for addr in [&rest_addr, &grpc_addr] {
        addr.parse::<std::net::SocketAddr>()
            .map_err(|_| ConfigError::InvalidAddr(addr.clone()))?;
    }

    if !["trace", "debug", "info", "warn", "error"].contains(&log_level.as_str()) {
        return Err(ConfigError::InvalidLogValue(log_level));
    }

    let s3 = None;
    let build_data_backend = BuildDataBackend::Local;
    let artifact_transfer_limits = merge_artifact_transfer_limits(&file.storage)?;
    let database =
        crate::database_config::merge(&data_dir, &cli.database, &env.database, &file.database)?;

    Ok(Config {
        database,
        config_dir,
        config_dir_source,
        data_dir,
        data_dir_source,
        rest_addr,
        grpc_addr,
        log_level,
        log_format,
        master_key_path,
        master_key_source,
        s3,
        build_data_backend,
        artifact_transfer_limits,
        setup_cli: cli.clone(),
        setup_env: env.clone(),
    })
}

fn merge_artifact_transfer_limits(
    storage: &StorageFile,
) -> Result<ArtifactTransferLimits, ConfigError> {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    let positive = |name: &str, value: u64| -> Result<u64, ConfigError> {
        if value == 0 {
            Err(ConfigError::InvalidS3(format!("{name} 须大于 0")))
        } else {
            Ok(value)
        }
    };
    let single_gib = positive(
        "artifact_single_file_limit_gib",
        storage
            .artifact_single_file_limit_gib
            .unwrap_or(DEFAULT_ARTIFACT_SINGLE_FILE_LIMIT_GIB),
    )?;
    let task_gib = positive(
        "artifact_task_limit_gib",
        storage
            .artifact_task_limit_gib
            .unwrap_or(DEFAULT_ARTIFACT_TASK_LIMIT_GIB),
    )?;
    if single_gib > task_gib {
        return Err(ConfigError::InvalidS3(
            "artifact_single_file_limit_gib 不得大于 artifact_task_limit_gib".into(),
        ));
    }
    let multipart_part_mib = positive(
        "multipart_part_size_mib",
        storage
            .multipart_part_size_mib
            .unwrap_or(DEFAULT_S3_MULTIPART_PART_SIZE_MIB),
    )?;
    let copy_part_mib = positive(
        "copy_part_size_mib",
        storage
            .copy_part_size_mib
            .unwrap_or(DEFAULT_S3_COPY_PART_SIZE_MIB),
    )?;
    if multipart_part_mib < 5 || copy_part_mib < 5 {
        return Err(ConfigError::InvalidS3(
            "multipart_part_size_mib 与 copy_part_size_mib 须至少为 5 MiB".into(),
        ));
    }
    let gib = |name: &str, value: u64| {
        value
            .checked_mul(GIB)
            .ok_or_else(|| ConfigError::InvalidS3(format!("{name} 数值过大")))
    };
    let mib = |name: &str, value: u64| {
        value
            .checked_mul(MIB)
            .ok_or_else(|| ConfigError::InvalidS3(format!("{name} 数值过大")))
    };
    let limits = ArtifactTransferLimits {
        single_file_limit: gib("artifact_single_file_limit_gib", single_gib)?,
        task_limit: gib("artifact_task_limit_gib", task_gib)?,
        multipart_threshold: mib(
            "multipart_threshold_mib",
            positive(
                "multipart_threshold_mib",
                storage
                    .multipart_threshold_mib
                    .unwrap_or(DEFAULT_S3_MULTIPART_THRESHOLD_MIB),
            )?,
        )?,
        multipart_part_size: mib("multipart_part_size_mib", multipart_part_mib)?,
        copy_object_limit: mib(
            "copy_object_limit_mib",
            positive(
                "copy_object_limit_mib",
                storage
                    .copy_object_limit_mib
                    .unwrap_or(DEFAULT_S3_COPY_OBJECT_LIMIT_MIB),
            )?,
        )?,
        copy_part_size: mib("copy_part_size_mib", copy_part_mib)?,
    };
    const S3_SINGLE_REQUEST_MAX: u64 = 5 * GIB;
    const S3_OBJECT_MAX: u64 = 5 * 1024 * GIB;
    if limits.multipart_threshold > S3_SINGLE_REQUEST_MAX
        || limits.multipart_part_size > S3_SINGLE_REQUEST_MAX
        || limits.copy_object_limit > S3_SINGLE_REQUEST_MAX
        || limits.copy_part_size > S3_SINGLE_REQUEST_MAX
        || limits.single_file_limit > S3_OBJECT_MAX
    {
        return Err(ConfigError::InvalidS3(
            "S3 单请求/分片不得超过 5 GiB，单文件不得超过 5 TiB".into(),
        ));
    }
    Ok(limits)
}

/// 覆盖层与文件层的主密钥路径统一解析：绝对路径原样用，相对路径按相对
/// 数据目录解析（[`AuthFile::master_key_path`] 同为相对基准）。
fn resolve_master_key_path(data_dir: &Path, path: &str) -> PathBuf {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        path
    } else {
        data_dir.join(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn master_key_source_follows_precedence_without_persisting_environment() {
        let dir = crate::test_tempdir::tempdir().expect("data dir");
        let config_path = dir.path().join(CONFIG_FILE_NAME);
        std::fs::write(&config_path, "[auth]\nmaster_key_path = 'file.key'\n")
            .expect("write config");

        let file_config = Config::load(
            crate::directories::Directories {
                config: dir.path().to_path_buf(),
                data: dir.path().to_path_buf(),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            Overrides::default(),
            Overrides::default(),
        )
        .expect("file value");
        assert_eq!(file_config.master_key_source, ConfigSource::File);
        assert_eq!(file_config.master_key_path, dir.path().join("file.key"));

        let env = Overrides {
            master_key_path: Some("env.key".into()),
            ..Overrides::default()
        };
        let config = Config::load(
            crate::directories::Directories {
                config: dir.path().to_path_buf(),
                data: dir.path().to_path_buf(),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            Overrides::default(),
            env.clone(),
        )
        .expect("environment override");
        assert_eq!(config.master_key_source, ConfigSource::Environment);
        assert_eq!(config.master_key_path, dir.path().join("env.key"));

        let cli = Overrides {
            master_key_path: Some("cli.key".into()),
            ..Overrides::default()
        };
        let config = Config::load(
            crate::directories::Directories {
                config: dir.path().to_path_buf(),
                data: dir.path().to_path_buf(),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            cli,
            env,
        )
        .expect("CLI override");
        assert_eq!(config.master_key_source, ConfigSource::Cli);
        assert_eq!(config.master_key_path, dir.path().join("cli.key"));
        assert_eq!(
            std::fs::read_to_string(config_path).expect("read config"),
            "[auth]\nmaster_key_path = 'file.key'\n"
        );
    }

    #[test]
    fn merge_returns_defaults_when_no_layer_overrides() {
        let cfg = merge(
            crate::directories::Directories {
                config: PathBuf::from("/tmp/data"),
                data: PathBuf::from("/tmp/data"),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            &Overrides::default(),
            &Overrides::default(),
            &FileConfig::default(),
        )
        .expect("空覆盖层合并应成功");

        assert_eq!(cfg.data_dir, PathBuf::from("/tmp/data"));
        assert_eq!(cfg.rest_addr, DEFAULT_REST_ADDR);
        assert_eq!(cfg.grpc_addr, DEFAULT_GRPC_ADDR);
        assert_eq!(cfg.log_level, DEFAULT_LOG_LEVEL);
        assert_eq!(cfg.log_format, LogFormat::Json);
        assert_eq!(
            cfg.master_key_path,
            PathBuf::from("/tmp/data").join(MASTER_KEY_FILE_NAME),
            "主密钥默认落数据目录内"
        );
        assert!(cfg.s3.is_none(), "未配置 S3 时后端为空");
        assert_eq!(
            cfg.artifact_transfer_limits,
            ArtifactTransferLimits::default(),
            "#124 默认单文件 10 GiB、单任务 20 GiB，并使用默认分段参数"
        );
    }

    #[test]
    fn artifact_transfer_limits_are_configurable_and_validated() {
        const MIB: u64 = 1024 * 1024;
        const GIB: u64 = 1024 * MIB;
        let file = FileConfig {
            storage: StorageFile {
                artifact_single_file_limit_gib: Some(3),
                artifact_task_limit_gib: Some(7),
                multipart_threshold_mib: Some(8),
                multipart_part_size_mib: Some(6),
                copy_object_limit_mib: Some(9),
                copy_part_size_mib: Some(5),
            },
            ..FileConfig::default()
        };
        let cfg = merge(
            crate::directories::Directories {
                config: PathBuf::from("/tmp/data"),
                data: PathBuf::from("/tmp/data"),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            &Overrides::default(),
            &Overrides::default(),
            &file,
        )
        .expect("自定义产物限额");
        assert_eq!(cfg.artifact_transfer_limits.single_file_limit, 3 * GIB);
        assert_eq!(cfg.artifact_transfer_limits.task_limit, 7 * GIB);
        assert_eq!(cfg.artifact_transfer_limits.multipart_threshold, 8 * MIB);
        assert_eq!(cfg.artifact_transfer_limits.multipart_part_size, 6 * MIB);
        assert_eq!(cfg.artifact_transfer_limits.copy_object_limit, 9 * MIB);
        assert_eq!(cfg.artifact_transfer_limits.copy_part_size, 5 * MIB);

        let invalid = FileConfig {
            storage: StorageFile {
                artifact_single_file_limit_gib: Some(8),
                artifact_task_limit_gib: Some(7),
                ..StorageFile::default()
            },
            ..FileConfig::default()
        };
        assert!(matches!(
            merge(
                crate::directories::Directories {
                    config: PathBuf::from("/tmp/data"),
                    data: PathBuf::from("/tmp/data"),
                    config_source: crate::config::ConfigSource::Default,
                    data_source: crate::config::ConfigSource::Default,
                },
                &Overrides::default(),
                &Overrides::default(),
                &invalid,
            ),
            Err(ConfigError::InvalidS3(_))
        ));

        let unsafe_single_request = FileConfig {
            storage: StorageFile {
                multipart_threshold_mib: Some(5121),
                ..StorageFile::default()
            },
            ..FileConfig::default()
        };
        assert!(matches!(
            merge(
                crate::directories::Directories {
                    config: PathBuf::from("/tmp/data"),
                    data: PathBuf::from("/tmp/data"),
                    config_source: crate::config::ConfigSource::Default,
                    data_source: crate::config::ConfigSource::Default,
                },
                &Overrides::default(),
                &Overrides::default(),
                &unsafe_single_request,
            ),
            Err(ConfigError::InvalidS3(_))
        ));
    }

    #[test]
    fn cli_beats_env_beats_file_beats_default() {
        let cli = Overrides {
            grpc_addr: Some("127.0.0.1:60001".into()),

            master_key_path: Some("/vol/cli.key".into()),
            ..Overrides::default()
        };
        let env = Overrides {
            grpc_addr: Some("127.0.0.1:60002".into()),
            rest_addr: Some("127.0.0.1:60003".into()),

            master_key_path: Some("/vol/env.key".into()),
            ..Overrides::default()
        };
        let file = FileConfig {
            database: DatabaseFile::default(),
            server: ServerFile {
                rest_addr: Some("127.0.0.1:60004".into()),
                grpc_addr: Some("127.0.0.1:60005".into()),
            },
            log: LogFile {
                level: Some("debug".into()),
                format: Some("pretty".into()),
            },
            auth: AuthFile {
                master_key_path: Some("/vol/file.key".into()),
            },

            storage: StorageFile::default(),
        };

        let cfg = merge(
            crate::directories::Directories {
                config: PathBuf::from("/tmp/data"),
                data: PathBuf::from("/tmp/data"),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            &cli,
            &env,
            &file,
        )
        .expect("各层齐全时合并应成功");

        // CLI 压过环境变量与文件。
        assert_eq!(cfg.grpc_addr, "127.0.0.1:60001");
        // 环境变量压过文件。
        assert_eq!(cfg.rest_addr, "127.0.0.1:60003");
        // 文件压过内置默认。
        assert_eq!(cfg.log_level, "debug");
        assert_eq!(cfg.log_format, LogFormat::Pretty);
        // 主密钥路径同样按 CLI > env > 文件 > 默认合并。
        assert_eq!(cfg.master_key_path, PathBuf::from("/vol/cli.key"));
    }

    #[test]
    fn master_key_path_merges_across_layers_and_resolves_relative() {
        // 文件层绝对路径：直接生效。
        let file_abs = FileConfig {
            auth: AuthFile {
                master_key_path: Some("/secure/volume/master.key".into()),
            },
            ..FileConfig::default()
        };
        let cfg = merge(
            crate::directories::Directories {
                config: PathBuf::from("/tmp/data"),
                data: PathBuf::from("/tmp/data"),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            &Overrides::default(),
            &Overrides::default(),
            &file_abs,
        )
        .expect("文件层绝对路径");
        assert_eq!(
            cfg.master_key_path,
            PathBuf::from("/secure/volume/master.key")
        );

        // 文件层相对路径：按相对数据目录解析。
        let file_rel = FileConfig {
            auth: AuthFile {
                master_key_path: Some("keys/master.key".into()),
            },
            ..FileConfig::default()
        };
        let cfg = merge(
            crate::directories::Directories {
                config: PathBuf::from("/tmp/data"),
                data: PathBuf::from("/tmp/data"),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            &Overrides::default(),
            &Overrides::default(),
            &file_rel,
        )
        .expect("文件层相对路径");
        assert_eq!(
            cfg.master_key_path,
            PathBuf::from("/tmp/data/keys/master.key")
        );

        // CLI/env 层压过文件层，相对路径同样按数据目录解析。
        let cli = Overrides {
            master_key_path: Some("my.key".into()),
            ..Overrides::default()
        };
        let cfg = merge(
            crate::directories::Directories {
                config: PathBuf::from("/tmp/data"),
                data: PathBuf::from("/tmp/data"),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            &cli,
            &Overrides::default(),
            &file_abs,
        )
        .expect("CLI 层");
        assert_eq!(cfg.master_key_path, PathBuf::from("/tmp/data/my.key"));

        // 无任何覆盖：数据目录内默认文件名。
        let cfg = merge(
            crate::directories::Directories {
                config: PathBuf::from("/tmp/data"),
                data: PathBuf::from("/tmp/data"),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            &Overrides::default(),
            &Overrides::default(),
            &FileConfig::default(),
        )
        .expect("默认");
        assert_eq!(
            cfg.master_key_path,
            PathBuf::from("/tmp/data").join(MASTER_KEY_FILE_NAME)
        );
    }

    #[test]
    fn sample_toml_parses_to_built_in_defaults() {
        let file = parse_toml(sample_toml()).expect("样例必须是合法 toml");

        // 样例值与内置默认一致——「生成即用」不改变启动行为的前提。
        let cfg = merge(
            crate::directories::Directories {
                config: PathBuf::from("/tmp/data"),
                data: PathBuf::from("/tmp/data"),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            &Overrides::default(),
            &Overrides::default(),
            &file,
        )
        .expect("样例合并应成功");
        assert_eq!(cfg.rest_addr, DEFAULT_REST_ADDR);
        assert_eq!(cfg.grpc_addr, DEFAULT_GRPC_ADDR);
        assert_eq!(cfg.log_level, DEFAULT_LOG_LEVEL);
        assert_eq!(cfg.log_format, LogFormat::Json);
        assert!(cfg.s3.is_none(), "样例注释掉 S3，保持未配置");

        // 带注释：样例要能当作文档读。
        assert!(
            sample_toml()
                .lines()
                .any(|l| l.trim_start().starts_with('#'))
        );
    }

    #[test]
    fn invalid_toml_and_unknown_field_are_rejected() {
        assert!(parse_toml("[auth]\nregistration_enabled = true\n").is_err());
        assert!(parse_toml("[metrics]\nauth = false\n").is_err());
        for old in [
            "[retention]\nretention_days=7",
            "[scheduler]\norphan_grace_minutes=0",
            "[triggers]\npoll_interval_minutes=13",
        ] {
            assert!(
                parse_toml(old).is_err(),
                "removed instance settings are not imported: {old}"
            );
        }
        assert!(matches!(
            parse_toml("==== not toml"),
            Err(ConfigError::InvalidToml(_))
        ));
        assert!(matches!(
            parse_toml("[server]\nrest_addrs = \"127.0.0.1:1\"\n"),
            Err(ConfigError::InvalidToml(_))
        ));
    }

    #[test]
    fn invalid_addr_and_log_values_are_rejected() {
        let bad_addr = Overrides {
            rest_addr: Some("not-an-addr".into()),
            ..Overrides::default()
        };
        assert!(matches!(
            merge(
                crate::directories::Directories {
                    config: PathBuf::from("/tmp/data"),
                    data: PathBuf::from("/tmp/data"),
                    config_source: crate::config::ConfigSource::Default,
                    data_source: crate::config::ConfigSource::Default,
                },
                &bad_addr,
                &Overrides::default(),
                &FileConfig::default()
            ),
            Err(ConfigError::InvalidAddr(_))
        ));

        let bad_level = Overrides {
            log_level: Some("loud".into()),
            ..Overrides::default()
        };
        assert!(matches!(
            merge(
                crate::directories::Directories {
                    config: PathBuf::from("/tmp/data"),
                    data: PathBuf::from("/tmp/data"),
                    config_source: crate::config::ConfigSource::Default,
                    data_source: crate::config::ConfigSource::Default,
                },
                &bad_level,
                &Overrides::default(),
                &FileConfig::default()
            ),
            Err(ConfigError::InvalidLogValue(_))
        ));

        let bad_format = Overrides {
            log_format: Some("xml".into()),
            ..Overrides::default()
        };
        assert!(matches!(
            merge(
                crate::directories::Directories {
                    config: PathBuf::from("/tmp/data"),
                    data: PathBuf::from("/tmp/data"),
                    config_source: crate::config::ConfigSource::Default,
                    data_source: crate::config::ConfigSource::Default,
                },
                &bad_format,
                &Overrides::default(),
                &FileConfig::default()
            ),
            Err(ConfigError::InvalidLogValue(_))
        ));
    }

    #[test]
    fn load_on_empty_dir_creates_layout_and_uses_generated_values() {
        let dir = crate::test_tempdir::tempdir().expect("临时目录");
        let cfg = Config::load(
            crate::directories::Directories {
                config: dir.path().to_path_buf(),
                data: dir.path().to_path_buf(),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            Overrides::default(),
            Overrides::default(),
        )
        .expect("空数据目录首次加载应成功");

        // 目录布局（ADR-0010）：db 位 + artifacts/ + backups/。
        assert!(dir.path().join(CONFIG_FILE_NAME).is_file());
        assert!(dir.path().join(ARTIFACTS_DIR).is_dir());
        assert!(dir.path().join(BACKUPS_DIR).is_dir());

        // 生成即用：以生成值（与内置默认一致）继续，不要求二次启动。
        assert_eq!(cfg.data_dir, dir.path());
        assert_eq!(cfg.rest_addr, DEFAULT_REST_ADDR);
        assert_eq!(cfg.grpc_addr, DEFAULT_GRPC_ADDR);

        // 样例带注释，可当文档读。
        let written = std::fs::read_to_string(dir.path().join(CONFIG_FILE_NAME)).unwrap();
        assert_eq!(written, sample_toml());
    }

    #[test]
    fn load_reads_existing_toml() {
        let dir = crate::test_tempdir::tempdir().expect("临时目录");
        std::fs::write(
            dir.path().join(CONFIG_FILE_NAME),
            "[server]\ngrpc_addr = \"127.0.0.1:60010\"\n",
        )
        .unwrap();

        let cfg = Config::load(
            crate::directories::Directories {
                config: dir.path().to_path_buf(),
                data: dir.path().to_path_buf(),
                config_source: crate::config::ConfigSource::Default,
                data_source: crate::config::ConfigSource::Default,
            },
            Overrides::default(),
            Overrides::default(),
        )
        .expect("既有 config.toml 应被读取");

        assert_eq!(cfg.grpc_addr, "127.0.0.1:60010");
        assert_eq!(cfg.rest_addr, DEFAULT_REST_ADDR);
    }
}
