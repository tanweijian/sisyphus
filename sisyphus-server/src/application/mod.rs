//! 后端中立的应用能力 seam。
//!
//! HTTP 层只消费这里定义的领域输入/输出，不直接知道 SQLite、PostgreSQL
//! 或令牌生成细节。每个后端在组合根装配自己的适配器。

pub(crate) mod agents;
pub(crate) mod execution;
pub(crate) mod identity;
pub(crate) mod management;
pub(crate) mod objects;
pub(crate) mod pat;
pub(crate) mod setup;
pub(crate) mod transfer;
