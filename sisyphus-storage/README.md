# sisyphus-storage

Server 的持久化实现 crate，第一层按业务能力划分：

| 模块 | 内容 |
| --- | --- |
| `bundle.rs` | Server 存储组合根与首次初始化的后端中立仓储/事务接口 |
| `sqlite/` | SQLite 连接池、查询实现、schema 迁移及适配器装配 |
| `projects/`、`execution/`、`agents/` | 项目、构建、Agent 的业务类型及仓储入口 |
| `artifacts/`、`logs/` | 产物与日志的业务接口；SQLite 元数据实现位于 `sqlite/` |
| `security/` | 凭据哈希与加密；用户、会话、令牌及审计的 SQLite 实现位于 `sqlite/` |
| `maintenance/` | 清理和一致性检查的业务类型；SQLite 查询位于 `sqlite/` |
| `object_store/` | S3 配置、客户端与对象键；SQLite 后端身份查询位于 `sqlite/` |

`sisyphus-server` 负责调用、授权与编排。生产启动调用 `StoreBundle::open_sqlite` 一次，再把结果注入 API 与 Engine。首次初始化通过 `SetupRepository` 读取状态，并以原子操作写入首位管理员、审计和初始化标记；接口不包含 SQLite 类型。其余仓储目前由同一 bundle 装配为 SQLite 实现；`from_sqlite_pool` 和 `sqlite_pool_compat` 留给需要直接准备或检查数据库状态的测试。PostgreSQL 适配器及其余业务接口按 [ADR-0030](../docs/adr/0030-sqlite-or-postgresql-database-backend.md) 后续落地。拆分决定见 [ADR-0031](../docs/adr/0031-storage-crate-boundary.md)。

迁移 SQL 位于 `src/sqlite/migrations/`，由 `sqlx::migrate!` 嵌入二进制。Server 在 `store`、`storage`、`logs`、`secrets` 下提供旧路径兼容导出。运行 `cargo test -p sisyphus-storage` 检查仓储、迁移和本地/S3 辅助逻辑。
