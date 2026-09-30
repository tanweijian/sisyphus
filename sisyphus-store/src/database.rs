//! Business persistence errors and query utilities.
pub use sisyphus_storage::database::now_ms;
/// store 层错误。
#[derive(Debug)]
pub enum StoreError {
    /// 数据库错误。
    Db(sqlx::Error),
    /// 迁移执行错误。
    Migrate(sqlx::migrate::MigrateError),
    /// 磁盘/文件 IO 错误（备份拷贝等）。
    Io(std::io::Error),
    /// Pipeline 定义未过 sisyphus-model 校验（整组透传给 API 层 422）。
    InvalidDefinition(Vec<sisyphus_model::validate::ValidationError>),
    /// 唯一冲突（如项目名已存在）。
    Unique(String),
    /// 目标不存在（项目、pipeline 等）。
    NotFound(String),
    /// 事务内条件更新未命中且重试耗尽（并发写冲突）。
    Conflict(String),
    /// 条件创建失败：资源已经存在（HTTP 412）。
    PreconditionFailed(String),
    /// 输入非法（如产物名含路径分隔符——产物名是磁盘路径段，非法名拒绝
    /// 落盘，票 #74）。
    Invalid(String),
    /// 定义 JSON 编解码失败（落库内容与 model 形态不符）。
    DefinitionJson(serde_json::Error),
    /// 数据行包含未知枚举值。
    InvalidStoredValue(String),
}

impl From<sqlx::Error> for StoreError {
    fn from(e: sqlx::Error) -> Self {
        StoreError::Db(e)
    }
}

impl From<sqlx::migrate::MigrateError> for StoreError {
    fn from(e: sqlx::migrate::MigrateError) -> Self {
        StoreError::Migrate(e)
    }
}

impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        StoreError::Io(e)
    }
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Db(e) => write!(f, "数据库错误：{e}"),
            StoreError::Migrate(e) => write!(f, "迁移错误：{e}"),
            StoreError::Io(e) => write!(f, "存储 IO 错误：{e}"),
            StoreError::InvalidDefinition(errors) => {
                write!(f, "Pipeline 定义校验失败（{} 处）", errors.len())
            }
            StoreError::Unique(what) => write!(f, "唯一冲突：{what}"),
            StoreError::NotFound(what) => write!(f, "不存在：{what}"),
            StoreError::Conflict(what) => write!(f, "并发写冲突：{what}"),
            StoreError::PreconditionFailed(what) => write!(f, "前置条件失败：{what}"),
            StoreError::Invalid(what) => write!(f, "输入非法：{what}"),
            StoreError::DefinitionJson(e) => write!(f, "定义 JSON 编解码失败：{e}"),
            StoreError::InvalidStoredValue(value) => write!(f, "存储值非法：{value}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<sisyphus_storage::database::StoreError> for StoreError {
    fn from(error: sisyphus_storage::database::StoreError) -> Self {
        match error {
            sisyphus_storage::database::StoreError::Db(e) => Self::Db(e),
            sisyphus_storage::database::StoreError::Migrate(e) => Self::Migrate(e),
            sisyphus_storage::database::StoreError::Io(e) => Self::Io(e),
        }
    }
}
