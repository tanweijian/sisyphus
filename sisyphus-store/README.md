# sisyphus-store

`store` 表示业务仓储及持久化流程；`sisyphus-storage` 表示通用数据库和对象存储基础设施。

业务持久化层拥有 SQLite/PostgreSQL 业务 SQL、行类型、事务、迁移集合、对象 key、日志编码和跨后端一致性流程（[ADR-0032](../docs/adr/0032-storage-infrastructure-and-business-persistence.md)）。依赖 model 与 storage，不依赖 proto 或 Server；密码 hash、token hash 和密文作为不透明值保存。

两个业务组合根 `SqliteStore` / `PostgresStore` 从 storage 的类型化数据库装配仓储，向 Server API/Engine 提供项目、Pipeline、身份、Agent、执行、对象及维护能力。没有 StoreBundle、PgStore 或旧仓储兼容入口。Server 提供目录策略、安全原语、协议转换和对象适配器。

业务迁移在 `src/{sqlite,postgres}/migrations/`，保留已发布版本、内容和校验和。既有 schema 与本地/S3 key 原地可读，无需转换或重新上传；SQLite 升级前备份由 storage 执行，PostgreSQL 安装身份校验由本层完成。

产物发布协调 pending → ready、临时对象核验和分片完成；删除队列协调 deleting 与重试；日志归档协调 pending/ready/lost 和正文清理。关系数据与对象存储不提供跨系统事务，一致性报告只读列出异常和积压。升级包沿用旧文件名 key、覆盖和删除规则。

`cargo test -p sisyphus-store` 运行 SQLite 业务契约。真实 PostgreSQL 契约使用 `SISYPHUS_TEST_POSTGRES_*` 并以 `--ignored` 运行；CI 在 PostgreSQL 14/18 上分别执行 Setup、身份、项目/执行、旧 schema、产物及升级包契约。Server 保持 API/Engine 集成测试。

各层职责与测试门槛见 [存储架构](../docs/architecture/storage-architecture.md)，备份恢复见 [存储运维](../docs/operations/storage-operations.md)。
