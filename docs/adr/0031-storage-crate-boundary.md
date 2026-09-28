# 0031 - 存储实现独立为 sisyphus-storage

日期：2026-09-27
状态：部分被 [ADR-0032](0032-storage-infrastructure-and-business-persistence.md) 取代

数据库后端与 S3 对象存储均已有明确规划（ADR-0030、ADR-0026），原 `sisyphus-server` 内的仓储、迁移、日志归档和 S3 客户端已形成独立的实现区域。因此将其移入 workspace 的 `sisyphus-storage` crate。`sisyphus-server` 继续负责启动配置合并、授权、REST/gRPC 和编排，并依赖存储 crate；Agent 依赖树不增加存储驱动。密码及 token 哈希、静态密钥加密随落库机制一起移入存储 crate；项目角色与动作档位的值域归 `sisyphus-model`，授权执行仍在 server。

这次拆分保留现有 SQLite 仓储行为、SQL 迁移和 S3 对象键格式，不执行数据迁移。旧 `sisyphus_server::store`、`storage`、`logs`、`secrets` 与配置中的 `S3Config` 暂由 server 重导出，减少现有调用者的迁移面。在这次拆分时，仓储接口仍暴露 `SqlitePool`；当时计划在实现 PostgreSQL 时才引入 ADR-0030 所需的双后端仓储接口与事务抽象，避免为拆分工作建立只有 SQLite 实现的假抽象。这一阶段的价值是把持久化代码及其依赖树集中在单独 crate，并让后续后端工作有明确落点。

crate 内部以业务能力分组：项目、执行、Agent、产物、日志和安全分别持有相关仓储及数据类型；跨产物与日志的维护任务集中在 `maintenance/`。共用 SQLite 连接与迁移放在 `database/`，S3 配置、客户端、对象键及后端身份放在 `object_store/`。`sisyphus-storage` 本身不再提供泛化的 `store/` 与 `storage/` 目录；Server 保留旧模块路径作为调用方兼容层。

Server 保留 Cookie/密码输入策略、仅用于 SSE 的 `job_end` 响应类型及 Prometheus 指标。存储仓储在构建终态条件更新命中后返回结果和耗时，由 Server 埋点；fail-fast 级联在事务提交后才返回该结果。角色值域在 model 中共享，Server 的 `auth::Role` 作为兼容适配器保留原有 `Role::parse` 错误类型，存储仓储使用 model 角色。

本决定修订 ADR-0009 中「存储模块留在 server crate」的拓扑选择；单 Server 进程及 Agent 与 Server 只共享 proto 契约的部署关系保持不变。

## 后续分阶段决定（票 #167）

数据库后端实施计划要求先建立 `StoreBundle`，再逐步迁移调用方。因此在只有 SQLite 实现的阶段，Server 启动组合根已经统一装配仓储，并先把首次初始化路径迁到后端中立的 `SetupRepository`：接口以业务操作表达读取和原子完成首建，不暴露 SQLite 连接或事务类型。其余仓储及 API、Engine 的旧构造入口仍可暂用 SQLite 类型，供后续批次逐步替换。这修订了上文「等实现 PostgreSQL 时才引入接口」的时点；不改变拆分阶段没有为所有仓储建立空壳抽象的理由。

## SQLite 适配器收口（票 #170）

API 与运行时改由 `StoreBundle` 装配后，SQLite 的池配置、SQL 查询实现与迁移脚本集中到 `sisyphus-storage/src/sqlite/`。`database/` 暂保留错误与时间工具的兼容导出；业务模块通过原有路径导出仓储类型，以保持现有调用方和部署兼容。生产 Server 不再直接接收 SQLite 池；仍需准备或检查数据库状态的测试使用 SQLite 专有入口。这修订了上文将共用 SQLite 连接与迁移放在 `database/` 的位置决定，后续 PostgreSQL 适配器按 ADR-0030 使用独立的查询和迁移集合。
