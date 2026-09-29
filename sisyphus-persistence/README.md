# sisyphus-persistence

业务持久化层（#177、#180、#181）拥有已发布的 SQLite 与 PostgreSQL 迁移集合，并将其注入 `sisyphus-storage`。Setup、用户、会话、PAT、审计、项目、Pipeline、成员、收藏、SCM 凭据、机密和全局 SMTP 配置的业务 SQL、行映射和事务由本 crate 持有。Server 的 SQLite API 与 Engine 使用这里的仓储；PostgreSQL 管理 API、调度和执行路径通过 BusinessManagement 取得项目业务仓储。密文由 Server 加解密，本层只保存和返回不透明字节。

迁移文件沿用已发布的版本与内容。既有 SQLite/PostgreSQL schema 无需数据转换；SQLite 的连接参数及迁移前备份和 PostgreSQL 的连接、权限检查仍由 sisyphus-storage 执行。旧 StoreBundle 与部分兼容仓储在分阶段迁移期间保留，最终由 #188 移除。

本地运行 `cargo test -p sisyphus-persistence` 和 `cargo test -p sisyphus-server --test rest_api` 验证 SQLite 与 Server 契约。真实 PostgreSQL 契约由 CI 的 PostgreSQL 14/18 矩阵运行。
