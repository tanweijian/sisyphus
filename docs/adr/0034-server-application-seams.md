# ADR-0034：Server 应用 seam 按垂直能力迁移

## 状态

已接受（PAT 管理作为第一条 tracer bullet）。

## 决策

Server 在 HTTP 传输 adapter 与 `sisyphus-store` 业务仓储之间按垂直能力
建立应用 seam。应用模块只表达业务输入、结果和应用错误，不暴露 Axum extractor、
HTTP 状态码、SQLx 驱动类型或连接池。SQLite 与 PostgreSQL 的差异留在应用模块内
的后端适配器中；不为全部仓储建立通用 trait。

PAT 管理的 seam 位于 `sisyphus-server/src/application/pat.rs`：它统一令牌生成、
哈希、名称/过期校验、唯一冲突重试、持久化和审计副作用。`api::tokens` 只负责
请求/响应 DTO 与 `ApiError` 映射；PostgreSQL runtime 的路由适配器只负责取得认证
用户、CSRF 判定和调用同一应用能力，因此不再保留第二份 PAT 业务流程。

项目管理 seam 位于 `sisyphus-server/src/application/management.rs`：Project 元数据、
成员与权限、个人收藏、任务机密、SCM 凭据以及项目异步删除在此统一双后端 dispatch、
校验、加密与审计。`api` 下对应模块继续拥有 HTTP DTO、认证上下文、授权 extractor
和协议错误映射；PostgreSQL runtime 不再保留这些端点的第二套 handler。Pipeline 与
Trigger 仍按后续垂直切片迁移，不因项目授权共用而提前并入本 seam。

## 约束

后续垂直切片应复制以下形态：

1. 在 `application/<capability>.rs` 定义窄业务输入/输出和错误。
2. 在同一模块内装配实际后端仓储适配器，保留后端专属 SQL、锁和事务语义。
3. HTTP 模块保留 DTO、认证/授权/CSRF、协议错误映射和 OpenAPI 描述。
4. 先以应用测试覆盖非 HTTP 规则，再用同一 Router 契约覆盖 SQLite 与 PostgreSQL
   的成功、失败和副作用。
5. 完成迁移时删除旧后端 handler 的业务重复实现。

该 seam 是 Server 内部模块，不单独创建 Cargo package；只有出现第二个真实 Rust
消费者时才重新评估 package 边界。

## Pipeline、Trigger、Build 与 Overview 切片（#196）

`application/execution.rs` 统一定义读写、修订版本、构建查询与统计、手动触发、
取消、两种重跑、触发器配置和概览快照。后端选择隐藏在应用能力中；SQLite
复用已有 `Engine` 与事件总线，PostgreSQL 复用 `PgEngine`，不将编排状态机复制到
HTTP 模块。从失败任务重跑在两个后端均在仓储迁移后调用引擎推进，并读回构建。

`api::execution_routes` 是该切片唯一的路由声明，两个运行面复用同一 handler、
认证、CSRF 和项目权限 extractor。HTTP 保留 JSON/OpenAPI DTO 与协议校验，应用
能力负责 cron/poll spec 的领域校验、配置默认值和 poll 重启的基线重置。
PostgreSQL 应用 adapter 读取初始化后可用的持久化能力，不为 Setup 打开 SQLite。

概览聚合 SQL、Agent 状态派生和本地日历日边界属于 `sisyphus-store::snapshot`；
应用层将同一份快照写入指标 recorder 并返回 HTTP DTO 所需的领域结果。
`tests/rest_contract/execution.rs` 由已有双后端 Router harness 执行相同断言，覆盖
并发首建、定义与快照、重跑、触发器配置、权限、审计语义和指标双消费。
