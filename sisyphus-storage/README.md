# sisyphus-storage

Server 的持久化实现 crate，第一层按业务能力划分：

| 模块 | 内容 |
| --- | --- |
| `bundle.rs` | Server 组合根：同一 SQLite 后端的仓储集合，及首次初始化的后端中立仓储/事务接口 |
| `projects/`、`execution/`、`agents/` | 项目配置、构建调度状态、Agent 与升级包 |
| `artifacts/`、`logs/` | 元数据、字节存取、删除/归档和各自的持久化接口 |
| `security/` | 用户、会话、令牌、凭据哈希、主密钥加密与审计 |
| `maintenance/` | 跨产物与日志的清理和一致性检查 |
| `database/`、`object_store/` | 共用 SQLite 连接/迁移和 S3 配置/客户端/对象键/身份 |
| `smtp_config.rs` | 全局 SMTP 配置仓储 |

`sisyphus-server` 负责调用、授权与编排。生产启动调用 `StoreBundle::open_sqlite` 一次，再把结果注入 API 与 Engine。首次初始化通过 `SetupRepository` 读取状态，并以原子操作写入首位管理员、审计和初始化标记；接口不包含 SQLite 类型。其余仓储目前仍由同一 bundle 装配为 SQLite 实现，`from_sqlite_pool` 和 `sqlite_pool_compat` 供 API、Engine、调度及测试逐步迁移。PostgreSQL 适配器及其余业务接口按 [ADR-0030](../docs/adr/0030-sqlite-or-postgresql-database-backend.md) 后续落地。拆分决定见 [ADR-0031](../docs/adr/0031-storage-crate-boundary.md)。

迁移 SQL 位于 `src/database/migrations/`，由 `sqlx::migrate!` 嵌入二进制。Server 在 `store`、`storage`、`logs`、`secrets` 下提供旧路径兼容导出。运行 `cargo test -p sisyphus-storage` 检查仓储、迁移和本地/S3 辅助逻辑。
