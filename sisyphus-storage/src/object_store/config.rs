//! S3 后端配置和值域。

use std::path::PathBuf;

/// 合并后的可选 S3 后端配置（凭据在 Debug 中脱敏）。
#[derive(Clone, PartialEq, Eq)]
pub struct S3Config {
    /// S3 兼容 endpoint（无尾斜杠）。
    pub endpoint: String,
    /// 签名用 region。
    pub region: String,
    /// bucket 名。
    pub bucket: String,
    /// 规范化后的根前缀（可空，无首尾 `/`）。
    pub prefix: String,
    /// Access key。
    pub access_key_id: String,
    /// Secret key。
    pub secret_access_key: String,
    /// path-style 寻址。
    pub path_style: bool,
    /// 可选额外 CA。
    pub ca_path: Option<PathBuf>,
}

impl std::fmt::Debug for S3Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Config")
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .field("access_key_id", &"***")
            .field("secret_access_key", &"***")
            .field("path_style", &self.path_style)
            .field("ca_path", &self.ca_path)
            .finish()
    }
}
