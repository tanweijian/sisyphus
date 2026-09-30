---
status: accepted
---

# 存储基础设施与业务持久化分层

日期：2026-09-28

> 2026-09-30 命名修订：为缩短 package 名称与 Rust 引用，业务仓储层统一命名为 `sisyphus-store`，组合根为 `SqliteStore` / `PostgresStore`。本次仅调整代码名称与路径，业务职责、数据库 schema、迁移校验和及对象 key 均保持不变；`sisyphus-storage` 继续表示通用存储基础设施。

`sisyphus-storage` 定义为只提供后端能力的存储基础设施：关系数据库连接、类型化的 SQLite/PostgreSQL 适配器、事务、迁移运行器，以及通用对象存储。对象存储提供 Local filesystem 与 S3 适配器；基础 `ObjectStore` 负责字节和对象生命周期，multipart、预签名等能力以可选能力 trait 暴露。该 crate 不定义业务实体、业务 key、业务状态、日志编码、安全原语或 API schema，也不读取 Server 的配置文件、环境变量和命令行参数。

业务 SQL、行映射、业务事务、数据库迁移集合、Artifact/Log 等业务对象的 key 规则和跨后端一致性状态机移入新的 `sisyphus-store` crate。它提供 `SqliteStore` 与 `PostgresStore`，分别使用 storage 的类型化数据库适配器；Server 只通过 store 的组合根使用业务仓储。`sisyphus-store` 可依赖 `sisyphus-model`，不依赖 `sisyphus-proto`；`sisyphus-storage` 不依赖业务 model、proto 或 Server。

Server 继续负责配置合并、目录策略、认证和安全原语（密码/token/session hash、主密钥生命周期、AEAD），store 只保存和返回 hash/ciphertext 等不透明值。数据库元数据与对象正文不使用伪跨系统事务；store 通过 pending/ready/deleting/lost 等状态、幂等操作和一致性修复任务处理部分成功。

实现中的进程级组合根为 `sisyphus-server/src/server.rs` 的 `Server`。它在 HTTP 模块之外装配配置衍生值、安全材料、事件总线、Agent 会话、应用能力和后台协作者；HTTP `AppState` 只作为 handler 状态，gRPC、通知、删除与调度分别接收窄运行能力。迁移期间 `AppState::from_persistence` 保留为明确的兼容转发入口。

迁移按阶段实施：先收缩 storage 到基础设施 API，再建立 store 并迁移业务仓储和迁移文件，随后把 Server 组合根切换为 `Storage → Store → API/Engine`，最后删除旧的 `store`、`storage`、`logs`、`secrets` 兼容重导出和 storage 内业务模块。现有 SQLite/PostgreSQL schema 与对象 key 必须保持可读，不做数据迁移；storage、store、Server 分别维护基础设施契约、业务双后端契约和集成测试。

## 取舍

不采用一个继续聚合全部内容的 `StoreBundle`，也不把所有查询压进完全后端中立的假 SQL 抽象。SQLite 与 PostgreSQL 的方言和锁语义由 store 的两个适配器保留，驱动类型只在 storage 与 store 边界内可见，Server 不接收 `SqlitePool`/`PgPool`。

本 ADR 取代 [ADR-0031](0031-storage-crate-boundary.md) 中“业务仓储、日志、产物和安全实现均归入 `sisyphus-storage`”的边界决定；数据库后端选择、对象格式和既有数据兼容要求继续遵循 [ADR-0030](0030-sqlite-or-postgresql-database-backend.md) 与 [ADR-0026](0026-optional-s3-build-artifact-spaces.md)。
