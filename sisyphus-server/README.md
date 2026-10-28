# sisyphus-server

sisyphus Server 二进制：单进程承载 web UI、REST API、编排调度与 Agent 通道（ADR-0005/0009）。

## 定位

单进程、单二进制部署（v1 设计规模约 100 台 Agent、日千级构建）：Web UI、REST API、编排调度、Agent gRPC 通道都在一个进程里，不 master/worker 分离、不做高可用集群。lib + bin 结构（ADR-0009）——`src/main.rs` 是薄壳，全部模块实现在库面 `sisyphus_server`，集成测试与二进制走同一组合根。

## 启动路径（`src/main.rs`）

解析 CLI → 合并配置（ADR-0010）→ 初始化 tracing（ADR-0019）→ Storage 类型化数据库 → Store 业务仓储与迁移 → 主密钥文件（ADR-0015）→ 装配 `Server`（SQLite）或 `postgres::Runtime`（Setup/PostgreSQL）→ 调度循环 + 通知钩子 + 触发器装配 → 绑定双端口 → 共用 REST Router（axum）与 gRPC（tonic）并行 serve + 心跳超时扫描。任一端口被占即启动失败，不带病运行半个服务。

## 模块结构

顶层库模块（`src/lib.rs`）：

| 模块 | 说明 |
| --- | --- |
| `api` | REST API 组合根：router、`AppState`、业务端点、认证/CSRF/授权中间件 |
| `setup` / `identity` / `pat` / `management` / `execution` / `agents` / `objects` / `transfer` | 按能力平铺的内部业务模块，统一 SQLite 与 PostgreSQL 的应用逻辑（ADR-0034） |
| `server` | SQLite 进程组合根；派生 HTTP、gRPC、通知及后台维护所需能力 |
| `auth` / `credentials` | 登录限流与认证装配；密码、token、session 原语由 Server 实现，项目角色与动作档位来自 `sisyphus-model`（ADR-0014/0032） |
| `config` | 启动配置：CLI flag > `SISYPHUS_` env > config.toml > 内置默认（ADR-0010） |
| `engine` | 构建编排状态机：统一触发入口 `start_build`、推进 `drive`、任务终态 `on_job_terminal`、`ResolvedJobSpec` 组装（ADR-0006） |
| `events` | 进程内事件总线：热通知、可丢、DB 重放兜底（build/job/agent 三类，容量 64 broadcast） |
| `grpc` | Agent 通道（gRPC）：token 认证握手、停用即踢线、心跳在线判定（15s/45s）、任务面 JobSpec 下发/JobAck/JobStatus/JobReported/CancelBuild（ADR-0007/0008） |
| `notify` | 构建终态通知钩子（留位点，SMTP 发送随 notify 批次接） |
| `sched` | 调度与下发：事件驱动单循环、全局 FIFO pending 池、在线+空槽+标签 AND 匹配、per-Agent 槽位、job 超时、build 级取消、fail-fast 级联、Agent 离线 orphan 宽限（ADR-0008） |
| `scm` | SCM 集成 trait 缝：poll 触发源探测隔离（真实 `git ls-remote`/`svn info` 随 scm 批次换入） |
| `security` | Server 拥有的机密加密和主密钥接口（ADR-0015/0032） |
| `log_events` | Server 合成的 SSE 任务终态事件；持久化日志编码归 store |
| `postgres` | PostgreSQL/Setup 组合根及其专属引擎、gRPC、触发器与维护任务，注入 `PostgresStore` |
| `trigger` | cron + poll 触发源：cron 按表达式节奏扫表、poll 按项目节奏轮询（ADR-0016） |

### `api/` 子模块

| 文件 | 说明 |
| --- | --- |
| `mod` | router + `AppState` + 中间件装配；业务端点全挂 `/api/v1/`，统一 JSON 错误形态 |
| `auth` | 认证中间件（cookie 会话 + Bearer PAT 双通道，401） |
| `policy` | 授权 extractor（项目 viewer/runner/admin 三档 + 全局 admin，403/404） |
| `csrf` | CSRF 防护中间件（cookie 会话非安全方法，Bearer 免疫，403） |
| `error` | 统一 JSON 错误形态：code + message + detail |
| `docs` | OpenAPI 契约（utoipa 5，注解即契约）+ snapshot 守护 |
| `health` | `GET /healthz`（不鉴权不查库，Docker HEALTHCHECK 探活） |
| `web` | 静态资源：本地覆盖目录 → 内嵌产物（rust-embed） |
| `projects` / `pipelines` / `members` / `secrets` / `triggers` / `builds` / `agents` / `audit` / `users` / `tokens` | 各业务域端点 |

### 持久化依赖

Storage 提供类型化数据库与通用对象能力；Store 拥有业务仓储、SQL、迁移、日志格式、对象 key 和维护状态机。HTTP 状态只持应用能力，HTTP/gRPC/后台任务不依赖彼此的状态或 DTO；SQLx 连接池只出现在仓储和测试夹具。旧兼容导出与 PostgreSQL 重复 Router 已删除。组合根、adapter 和应用 seam 的职责及测试边界见 [ADR-0034](../docs/adr/0034-server-application-seams.md)，存储依赖与门槛见 [存储架构](../docs/architecture/storage-architecture.md)。

### `engine/` 子模块

| 文件 | 说明 |
| --- | --- |
| `mod` | 状态机：`start_build`（组装 `BuildSnapshot` 入队）、`drive`（FIFO 放行 → 阶段按序 → when 求值 → 任务并行下发 → 终态收集）、`on_job_terminal`（推进/自动重试/fail-fast 级联） |
| `spec` | `ResolvedJobSpec` 组装：变量替换、env 合并、机密按名解密注入、三级 when 求值过滤、隐式容器标签、SCM 上下文——proto `JobSpec` 的源 |

## 配置

- **优先级**：CLI flag > `SISYPHUS_` 前缀环境变量 > `config.toml` > 内置默认（ADR-0010）。
- **独立目录**（ADR-0035）：`--config-dir` / `SISYPHUS_CONFIG_DIR` 定位启动 `config.toml`；`--data-dir` / `SISYPHUS_DATA_DIR` 定位 SQLite、身份、主密钥、对象正文、备份与锁。默认采用 Linux XDG 或 Windows LocalAppData 用户目录，具体规则与部署权限见仓库 [README](../README.md)。两个覆盖项的相对路径以启动工作目录为基准；相对主密钥路径仍以数据目录为基准。定位或权限失败即退出。
- **默认端口**：REST `0.0.0.0:8080`、Agent gRPC `127.0.0.1:50051`（各自独立监听，ADR-0005 端口合并策略推迟）。
- **日志**：默认 stdout JSON，可切 pretty；`RUST_LOG` 整体胜出（ADR-0019）。
- **注册开关**：默认关（账号由全局 admin 建）；**机密防护边界**见 ADR-0015（防 DB 单独泄露，数据目录整体失守无解）。

## 构建

Cargo package 为 `sisyphus-server`，可执行文件为 `sisyphus`（Windows 为 `sisyphus.exe`）。

```bash
cargo build -p sisyphus-server
cargo test -p sisyphus-server
cargo clippy -p sisyphus-server -- -D warnings
```

### 数据库迁移工作流

迁移 SQL 在 `../sisyphus-store/src/{sqlite,postgres}/migrations/`，经 `sqlx::migrate!` 编译期嵌入。查询使用运行时 `sqlx::query()` 与绑定参数，CI 构建无需 `DATABASE_URL` 或 `.sqlx/` 离线缓存。启动时自动前向迁移、迁移前自动备份，不支持降级。

### REST 契约与 OpenAPI snapshot 守护

端点由 utoipa 注解生成 OpenAPI；开发文档需运行 `cargo run -p sisyphus-server --features dev-docs -- --data-dir ./data`，在启用 `dev-docs` 的 debug 构建浏览 `/swagger-ui/`（release 不挂载文档路由）。默认构建不包含 Swagger 资产，OpenAPI 生成与快照守护仍保留。范围见 [开发文档构建 spec](../docs/specs/server-dev-docs-feature.md)。契约快照 `tests/snapshots/openapi.json` 入 git，漂移被 snapshot 比对测试拦下。有意变更契约后：

```bash
UPDATE_SNAPSHOTS=1 cargo test -p sisyphus-server    # 重写快照
```

### 集成测试纪律

REST 端点经 `tower::ServiceExt::oneshot` 进程内驱动 `api::router`，不起 socket、不 spawn 进程（Spec B2a）——测试与二进制共用同一装配。

`tests/rest_contract.rs` 的 SQLite 与 PostgreSQL 用例运行同一组完整 Router 契约；PostgreSQL 用例需配置隔离的 `SISYPHUS_TEST_POSTGRES_*` 数据库并使用 `--ignored`。`rest_contract/platform.rs` 覆盖公共设施、静态资源与中间件顺序，`tests/snapshots/openapi.json` 和 Web API 清单检查保护外部协议。

## 与其它 crate 的关系

- 依赖 `sisyphus-proto`（gRPC 契约）、`sisyphus-model`（定义模型与保存校验）及 `sisyphus-storage`（持久化实现）。
- 经 gRPC 通道（proto）与 `sisyphus-agent` 交互：下发 `JobSpec`、收 `JobAck`/`JobStatus`/`JobReported`/日志流、下发 `CancelBuild`/升级/工作区/缓存指令。

## 参见

- [ADR-0004](../docs/adr/0004-sqlite-sqlx-local-artifacts.md)、[ADR-0005](../docs/adr/0005-axum-rest-sse-rust-embed.md)、[ADR-0006](../docs/adr/0006-pipeline-data-model-and-execution-semantics.md)、[ADR-0008](../docs/adr/0008-scheduling-and-agent-routing.md)、[ADR-0010](../docs/adr/0010-v1-release-form-and-installation-experience.md)、[ADR-0014](../docs/adr/0014-auth-and-user-model.md)、[ADR-0015](../docs/adr/0015-secrets-and-audit-log.md)、[ADR-0019](../docs/adr/0019-server-observability.md)
- [顶层 README](../README.md)、[CONTEXT.md](../CONTEXT.md)

运行策略与保留期通过 `/api/v1/config/instance` 的 `runtime` 设置组管理：Agent 离线宽限默认 10 分钟（允许 0），新 SCM 轮询触发器默认 5 分钟，两类保留期各默认 30 天。提交完整的 `runtime` 组不会覆盖注册、metrics 或 SMTP；响应提供已保存值、当前生效快照和逐字段待重启差异。运行期间保存后重启生效，首次 Setup 保留期与首位管理员原子提交，并在同进程启用业务时直接使用。本地产物和日志归档保留期独立，S3 产物永久保留；既有触发器的周期不回写。运行策略不读取 CLI、环境变量或 config.toml，旧文件设置直接报未知字段。
