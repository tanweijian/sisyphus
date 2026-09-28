# 存储基础设施与业务持久化分层重构

## Problem Statement

当前 `sisyphus-storage` 同时承担数据库驱动、对象存储、业务仓储、业务迁移、Artifact/Log 语义、安全原语和部分 API 类型。它公开了 Project、Build、Job、Agent、User、Secret 等业务概念，并通过 `StoreBundle` 把全部持久化能力聚合在一起，导致 Server、数据库驱动和业务模型形成紧耦合。

这种边界使 SQLite/PostgreSQL 的后端差异、对象存储的后端差异和业务事务语义混在同一 package 中。未来更换后端、复用通用存储能力、测试基础设施或演进业务 schema 都会牵动不相关模块。现有实现还让 `sisyphus-storage` 依赖业务 model、proto、API schema、认证加密和日志压缩库，与“纯粹的数据库和对象存储统一能力”目标不符。

## Solution

把 workspace 拆成两层：

- `sisyphus-storage` 成为存储基础设施，只提供关系数据库后端、事务和迁移运行器，以及 Local filesystem/S3 通用对象存储。它不定义业务实体、业务 key、业务状态、日志编码、安全原语或 API schema，也不读取 Server 配置来源。
- 新建 `sisyphus-persistence` 作为业务持久化层，拥有业务 SQL、行映射、业务事务、业务迁移集合、Artifact/Log 等对象语义、key 规则和跨后端一致性状态机。它提供 SQLite 与 PostgreSQL 两套实现，使用 storage 的类型化后端适配器。
- Server 继续拥有配置合并、目录策略、认证和安全原语，并在组合根按 `Storage → Persistence → API/Engine` 装配。Server 的生产 API 与 Engine 不接收 SQLite/PostgreSQL 驱动类型。

重构分阶段进行，保持现有 SQLite/PostgreSQL schema 与对象 key 可读，不做数据迁移；迁移完成后删除旧的 `store`、`storage`、`logs`、`secrets` 兼容重导出和 storage 内业务模块。

## User Stories

1. 作为 Server 维护者，我希望 `sisyphus-storage` 只表达数据库和对象存储能力，以便基础设施边界不随业务领域增长。
2. 作为 Server 维护者，我希望业务仓储独立在 `sisyphus-persistence`，以便业务 SQL 和后端驱动实现可以单独演进。
3. 作为 Server 维护者，我希望通过 `Storage → Persistence → API/Engine` 装配应用，以便组合根清楚表达依赖方向。
4. 作为数据库适配器维护者，我希望 SQLite 和 PostgreSQL 由各自类型化适配器实现，以便保留真实 SQL 方言和锁语义。
5. 作为业务仓储维护者，我希望同一业务操作在 SQLite 与 PostgreSQL 下保持相同的可观察结果，以便部署者更换关系后端时不改变产品语义。
6. 作为对象存储维护者，我希望 Local filesystem 与 S3 实现同一个基础对象 API，以便业务代码不依赖具体对象后端。
7. 作为对象存储维护者，我希望 multipart 和预签名以可选能力提供，以便 Local backend 不被迫模拟 S3 特有能力。
8. 作为部署配置维护者，我希望 Server 解析配置文件、环境变量、CLI 和 data directory，再把类型化配置传给 storage，以便 storage 不承担部署策略。
9. 作为迁移维护者，我希望 storage 只运行迁移集合而不认识业务表，以便 schema 归属于拥有业务语义的 persistence。
10. 作为迁移维护者，我希望现有 SQLite 与 PostgreSQL schema 可以原地向前升级，以便部署实例不需要数据搬迁。
11. 作为对象数据维护者，我希望现有 Artifact/Log object key 继续可读，以便重构不产生孤儿对象或要求重新上传。
12. 作为 Artifact/Log 业务维护者，我希望 key 规则、元数据和 ready/pending 等状态由 persistence 统一维护，以便对象正文和关系数据有明确的业务所有者。
13. 作为一致性维护者，我希望数据库和对象存储不伪装成一个跨系统事务，以便部分成功可以通过 pending、ready、deleting、lost 状态和修复任务恢复。
14. 作为认证维护者，我希望密码、token、session hash 和主密钥/AEAD 原语继续由 Server 管理，以便 persistence 只处理不透明的 hash/ciphertext。
15. 作为 Agent/Server 协议维护者，我希望 storage 不依赖 `sisyphus-proto`，以便 Agent 依赖树和存储后端保持独立。
16. 作为领域模型维护者，我希望 persistence 可以依赖 `sisyphus-model` 保存 Pipeline 和快照，以便业务持久化仍使用统一的领域模型。
17. 作为测试维护者，我希望基础设施契约只验证数据库/对象 API，以便不会用业务测试掩盖后端基础设施问题。
18. 作为测试维护者，我希望 persistence 契约覆盖双后端的业务事务、唯一性、外键、并发构建编号和状态转换，以便验证真正的业务等价性。
19. 作为 Server 维护者，我希望保留现有 API、调度、Engine 和 Setup 的可观察行为，以便这次重构不改变产品功能。
20. 作为 Server 维护者，我希望 Server 生产代码不接收 `SqlitePool` 或 `PgPool`，以便驱动类型不会重新泄漏到上层。
21. 作为迁移执行者，我希望先收缩 storage、再建立 persistence、再切换 Server 组合根，最后删除兼容层，以便每个阶段都可编译和验证。
22. 作为维护者，我希望旧 Server 重导出只在迁移阶段存在，完成后被删除，以便兼容层不会变成永久架构。
23. 作为 CI 维护者，我希望 storage、persistence 和 Server 分别有自己的测试门槛，以便失败能定位到基础设施、业务持久化或集成层。
24. 作为代码评审者，我希望 crate 依赖图明确禁止 storage 依赖业务 model、proto、Server 和 API schema，以便边界能通过静态依赖检查维护。
25. 作为未来功能开发者，我希望可以在不修改通用 storage API 的情况下新增业务仓储，以便业务扩展不会污染基础设施接口。

## Implementation Decisions

- 保留 `sisyphus-storage` 这个名称给存储基础设施；新增 `sisyphus-persistence` 表示业务持久化实现。
- storage 提供关系数据库生命周期、类型化 SQLite/PostgreSQL 数据库句柄、事务能力和迁移运行器。persistence 向 storage 提供对应后端的业务迁移集合；storage 不内嵌业务 schema。
- storage 提供通用 `ObjectStore` 基础能力，覆盖对象 key、metadata、流式读写、head、list、delete 等对象生命周期操作；multipart、预签名等以可选能力接口表达。Local filesystem 与 S3 为独立适配器。
- persistence 提供 `SqlitePersistence` 与 `PostgresPersistence`，分别持有业务查询、行映射、业务事务和迁移集合；不采用运行时泛型 SQL 驱动或掩盖方言差异的假统一查询抽象。
- Server 组合根构造 storage 和 persistence，并向 API/Engine 注入 persistence 的业务组合根。Server、API、调度和 Engine 不暴露具体数据库驱动类型。
- 业务对象的 key 规则、Artifact/Log 元数据、日志编码、压缩格式、一致性检查和修复任务归 persistence；它们不再由通用 storage 解释。
- Server 保留配置读取与合并、data directory 规划、密码/token/session hash、主密钥生命周期和 AEAD 加解密。persistence 只接收/返回 hash、ciphertext 等不透明值。
- DB 元数据和对象正文之间不提供跨系统两阶段事务。persistence 使用 pending/ready/deleting/lost 等状态、幂等写入、发布和删除操作，以及一致性检查/修复流程处理部分成功。
- 迁移阶段保持既有 SQLite/PostgreSQL schema、版本顺序和对象 key 兼容，不执行跨后端数据迁移，不改变 Artifact/Log retention 或 S3 行为。
- 实施顺序为：收缩 storage 基础设施 API；新建 persistence 并迁移业务模块和业务迁移；切换 Server 组合根；迁移调用方和测试；删除旧兼容重导出及 storage 内业务模块；最后执行依赖和发布物边界检查。
- 不新增 `sisyphus-security` package；当前安全原语仍属于 Server，避免为现有单 Server 使用场景增加额外公共层。

## Testing Decisions

- 测试通过最高可观察 seam 验证，不断言 SQL 文本、连接池内部结构或模块私有调用顺序。
- storage 测试数据库连接/事务/迁移运行器，以及 Local/S3 对象 API 的基础和能力 trait 契约；对象测试覆盖流式读写、head/list/delete、multipart/预签名能力边界和错误映射。
- persistence 测试 SQLite/PostgreSQL 双后端的业务契约，包括 schema 向前升级、Setup 原子性、唯一性、外键、并发构建编号、状态转换、Artifact/Log 元数据发布和跨后端一致性状态机。
- Server 集成测试继续使用现有 `AppState`、路由、Engine、Setup 和 REST/gRPC fixtures，验证 API、调度、认证、对象上传/下载和日志归档行为不变。
- 增加静态依赖检查，确认 storage 不依赖 `sisyphus-model`、`sisyphus-proto`、Server、API schema、认证库、加密库和日志压缩库；确认 Server 生产路径不接收 `SqlitePool`/`PgPool`。
- 使用现有 isolated SQLite fixtures 和 Server router fixtures 作为先例；PostgreSQL 业务契约运行真实受支持版本，不用 mock 证明 SQL 方言或事务兼容性。
- 兼容性验收读取既有 schema 和对象 key，确认升级后用户、Pipeline、Build、Artifact、Log Archive 和对象引用仍可访问；不把“能启动空库”视为迁移成功。

## Out of Scope

- 不改变 REST、gRPC、Web UI、Pipeline、Build、Job、Agent、Artifact 或 Log 的产品语义。
- 不新增 MySQL、MariaDB、MongoDB 或其他关系/非关系数据库后端。
- 不提供 SQLite 与 PostgreSQL 之间的自动数据迁移工具、在线切换或回滚迁移。
- 不提供 DB 与对象存储之间的分布式事务、两阶段提交或一致性强保证。
- 不把本地产物、日志正文、主密钥或 S3 配置迁入关系数据库。
- 不增加 Server 集群、高可用、分布式调度或第二个 Server 实例协作。
- 不在本规格中重做安全策略、认证流程、密钥轮换策略、日志协议或 Artifact/Log retention 策略。
- 不保留旧 `sisyphus_server::store/storage/logs/secrets` 重导出作为长期公共 API。

## Further Notes

- 本规格落实 [ADR-0032](../adr/0032-storage-infrastructure-and-business-persistence.md)，并部分取代 [ADR-0031](../adr/0031-storage-crate-boundary.md) 的旧 package 边界。
- GitHub Issue 是本规格的正式任务入口；发布时使用 `ready-for-agent` 标签。
- 当前 `sisyphus-storage` 的业务模块和迁移文件可先作为迁移源，完成分层后再删除；迁移过程中不得通过复制一套平行实现长期双轨运行。
