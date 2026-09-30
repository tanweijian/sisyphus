//! Business installation and PostgreSQL errors.
/// Connection and schema errors are categorized without echoing credentials.
#[derive(Debug)]
pub enum PgError {
    /// Connection or TLS handshake failed.
    Connect(String),
    /// Application account cannot create tables in the application schema.
    Privilege(String),
    /// Forward migration failed.
    Migration(String),
    /// Local and database installation identities disagree.
    Identity(String),
    /// Local identity file could not be read or written.
    Io(std::io::Error),
    /// An authentication query failed.
    Query(String),
}

impl std::fmt::Display for PgError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connect(e) => write!(f, "PostgreSQL 连接失败：{e}"),
            Self::Privilege(e) => write!(f, "PostgreSQL schema 权限不足：{e}"),
            Self::Migration(e) => write!(f, "PostgreSQL 迁移失败：{e}"),
            Self::Identity(e) => write!(f, "安装身份不匹配：{e}"),
            Self::Io(e) => write!(f, "安装身份文件 IO 失败：{e}"),
            Self::Query(e) => write!(f, "PostgreSQL 查询失败：{e}"),
        }
    }
}

impl std::error::Error for PgError {}

impl From<sisyphus_storage::postgres::PgError> for PgError {
    fn from(error: sisyphus_storage::postgres::PgError) -> Self {
        match error {
            sisyphus_storage::postgres::PgError::Connect(e) => Self::Connect(e),
            sisyphus_storage::postgres::PgError::Privilege(e) => Self::Privilege(e),
            sisyphus_storage::postgres::PgError::Migration(e) => Self::Migration(e),
            sisyphus_storage::postgres::PgError::Query(e) => Self::Query(e),
        }
    }
}
