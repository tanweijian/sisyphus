# sisyphus-persistence

业务持久化层（#177、#180）。本 crate 拥有已发布的 SQLite 与 PostgreSQL 迁移 SQL，并将对应迁移集合注入 `sisyphus-storage`。`SqlitePersistence` 与 `PostgresPersistence` 提供 Setup 状态和首位管理员的原子创建入口；用户、会话、PAT 与审计的业务 SQL、行映射和事务也由本 crate 持有。其他业务仓储通过 `into_legacy_bundle` / `into_legacy_store` 暂时交给旧实现。

迁移文件从 storage 原路径原样移动。版本号、SQL 内容及 sqlx 校验和不变，因此旧实例仍可向前迁移。SQLite 的连接参数和迁移前备份由 storage 执行；PostgreSQL 的连接、权限检查和迁移失败分类仍由 storage 执行。Server 只把已解析的配置与路径传给本 crate。

本地运行 `cargo test -p sisyphus-persistence` 验证 SQLite Setup 与身份契约。真实 PostgreSQL 契约由 CI 的 PostgreSQL 14/18 矩阵运行。
