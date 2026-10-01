# ADR-0034：Server 应用 seam 按垂直能力迁移

## 状态

已接受；#193–#199 已完成双后端垂直切片与 Router 收口（父票 #189）。

2026-10-01 目录简化：应用能力按业务名平铺在 `src/`，删除只声明子模块的
`application/mod.rs`；`database_runtime.rs` 与其子目录合为 `postgres/`，内部文件
使用 `engine.rs`、`grpc.rs`、`trigger.rs`、`maintenance.rs`。能力接口、后端选择与
依赖方向沿用本 ADR；目录层级不承担额外职责。下文路径已同步为当前结构。

## 决策

Server 在 HTTP 传输 adapter 与 `sisyphus-store` 业务仓储之间按垂直能力
建立应用 seam。应用模块只表达业务输入、结果和应用错误，不暴露 Axum extractor、
HTTP 状态码、SQLx 驱动类型或连接池。SQLite 与 PostgreSQL 的差异留在应用模块内
的后端适配器中；不为全部仓储建立通用 trait。

PAT 管理的 seam 位于 `sisyphus-server/src/pat.rs`：它统一令牌生成、
哈希、名称/过期校验、唯一冲突重试、持久化和审计副作用。`api::tokens` 只负责
请求/响应 DTO 与 `ApiError` 映射。两个组合根注入同一 PAT 应用能力，共用认证与
CSRF 中间件，不保留 PostgreSQL 专属 PAT 路由或转发 handler。

项目管理 seam 位于 `sisyphus-server/src/management.rs`：Project 元数据、
成员与权限、个人收藏、任务机密、SCM 凭据以及项目异步删除在此统一双后端 dispatch、
校验、加密与审计。`api` 下对应模块继续拥有 HTTP DTO、认证上下文、授权 extractor
和协议错误映射；PostgreSQL runtime 不再保留这些端点的第二套 handler。Pipeline 与
Trigger 属于下述 execution seam，复用 management 的项目权限能力。

## 约束

后续垂直切片应复制以下形态：

1. 在 `src/<capability>.rs` 定义窄业务输入/输出和错误，应用模块保持 crate 内可见。
2. 在同一模块内装配实际后端仓储适配器，保留后端专属 SQL、锁和事务语义。
3. HTTP 模块保留 DTO、认证/授权/CSRF、协议错误映射和 OpenAPI 描述。
4. 先以应用测试覆盖非 HTTP 规则，再用同一 Router 契约覆盖 SQLite 与 PostgreSQL
   的成功、失败和副作用。
5. 完成迁移时删除旧后端 handler 的业务重复实现。

该 seam 是 Server 内部模块，不单独创建 Cargo package；只有出现第二个真实 Rust
消费者时才重新评估 package 边界。

## Pipeline、Trigger、Build 与 Overview 切片（#196）

`src/execution.rs` 统一定义读写、修订版本、构建查询与统计、手动触发、
取消、两种重跑、触发器配置和概览快照。后端选择隐藏在应用能力中；SQLite
复用已有 `Engine` 与事件总线，PostgreSQL 复用 `PgEngine`，不将编排状态机复制到
HTTP 模块。从失败任务重跑在两个后端均在仓储迁移后调用引擎推进，并读回构建。

`api::execution_routes` 是该切片唯一的路由声明，共用 Router 统一安装认证与
CSRF，handler 使用项目权限 extractor。HTTP 保留 JSON/OpenAPI DTO 与协议校验，应用
能力负责 cron/poll spec 的领域校验、配置默认值和 poll 重启的基线重置。
PostgreSQL 应用 adapter 读取初始化后可用的持久化能力，不为 Setup 打开 SQLite。

概览聚合 SQL、Agent 状态派生和本地日历日边界属于 `sisyphus-store::snapshot`；
应用层将同一份快照写入指标 recorder 并返回 HTTP DTO 所需的领域结果。
`tests/rest_contract/execution.rs` 由已有双后端 Router harness 执行相同断言，覆盖
并发首建、定义与快照、重跑、触发器配置、权限、审计语义和指标双消费。

## 双后端 Router 与组合根收口（#199）

`Server` 是 SQLite 的进程组合根，拥有仓储、引擎、调度、会话和配置，并派生
`GrpcRuntime`、通知器、删除执行器与 HTTP 所需的窄状态。`postgres::Runtime`
负责未选择数据库时的 Setup 与 PostgreSQL 启动；Setup 完成后发布持久化就绪入口，
应用能力从同一入口读取仓储。两者都通过 `http_state()` 注入 `api::AppState`，由
唯一 `api::router` 装配所有 REST、SSE、metrics、health、开发期文档及静态 web。
`AppState` 只持有应用能力和 metrics 鉴权开关；后台任务与 gRPC 不再从 HTTP 状态派生。
旧 PostgreSQL Router、management/object HTTP 适配器及 `From<AppState>` 兼容入口已删除。

依赖方向为 adapter → 应用能力模块 → store → storage；组合根负责配置和注入。
HTTP adapter 拥有 DTO、OpenAPI、extractor、协议错误和中间件，不能反向成为应用、
gRPC、通知或维护任务的依赖。数据库 SQL、驱动、事务、业务迁移和对象持久状态仍归
store/storage；应用接口不暴露 Axum、HTTP 状态码或 SQLx 连接池。

`src/transfer.rs` 统一 Artifact / Log Archive 传输的后端仓储调用、上传锁、
发布与删除流程，并接入 `objects` 的维护能力。SSE 使用窄 `LogSessions` 接口，SQLite
与 PostgreSQL 的通道适配器实现订阅、取消订阅及重放；PostgreSQL 历史 Agent 的持久
日志轮询留在应用 seam。它保留现有日志、归档、Local/S3 key 与状态机，不创建全仓储 trait。

路由只有三类入口：公开 Setup/login/register/Agent 注册、Agent-token 传输、用户认证。
所有用户路由统一执行认证 → cookie CSRF → handler 授权；Bearer PAT 豁免 cookie CSRF，
两族 token 不互认。未知 `/api` 前缀保持 JSON 404；其他未匹配路径沿用覆盖目录 →
内嵌资源 → SPA 的解析顺序。`/healthz` 对双后端与未选择状态统一返回既有 OpenAPI
契约的 200 JSON；删除 #193 的 PostgreSQL 204 临时例外。metrics 保留配置鉴权，Swagger
与 OpenAPI JSON 只在启用 `dev-docs` 的 debug 构建暴露（ADR-0005 构建补充）。无需新增 HTTP crate。

## 测试 seam

`tests/rest_contract.rs` 对 SQLite 与真实 PostgreSQL 驱动相同的完整 Router，断言
HTTP 成功、错误、权限与审计副作用；`rest_contract/platform.rs` 同时覆盖未选择状态、
公共设施、静态 web、各路由组认证顺序及 token 隔离。REST 测试使用 `oneshot`；非 HTTP
规则在应用/仓储 seam 测试，Agent 协议与调度闭环使用窄 gRPC runtime。OpenAPI snapshot
和 Web API 清单共同约束协议漂移，workspace 测试继续验证 Server/Agent 兼容性。
此收口不修改 proto、数据库 schema、对象 key、发布形态或调度语义。

## 父票验收收口（#189）

应用 seam 隐藏完整业务操作，而不止后端仓储转发。`transfer/artifacts.rs` 拥有
上传/下载声明及构建快照回退、目录清单与不可变文件校验、传输配额、集合发布、
历史 attempt 寻址、下载正文缺失时的持久状态更新，以及列表读取时的本地正文恢复。
`transfer/log_archives.rs` 拥有归档许可、终态登记、Local/S3 选择、正文发布和丢失确认
后的清理。HTTP handler 保留 DTO、body/header 解码、响应流和业务错误的 HTTP 映射；
对象存储、S3 客户端和传输限额不再作为 HTTP 可访问状态公开。

S3 上传许可与完成仍先检查后端可用性并持有上传锁，再解码请求体；许可还在解码前
检查上传声明。这个分阶段应用入口保留原有错误优先级与锁作用域，不要求 HTTP
理解仓储锁的实现。日志上传同样在解码索引头前完成 Agent 归属、后端和 pending 检查。
临时正文由应用能力管理，接收、写入或发布失败时清理，避免失败重试遗留文件。

执行面直接复用 management 的项目授权能力；HTTP permission extractor 仅声明所需
权限，不另复制项目存在性、管理员旁路和成员角色规则。

共享 Router 契约增加未完成集合的不可见性、并发集合发布与幂等重试、产物正文丢失
的一致性诊断与重新上传恢复，以及日志 pending、错误正文与成功重试。指标是进程级
能力，因此双后端套件串行采样，通过 `/metrics` 的计数增量验证取消幂等性，避免
后端实例或前一场景累积的计数影响断言。
