# Sisyphus

自托管 CI/CD 平台：单二进制 Server + 全平台 Agent，流水线定义存服务端数据库、经 Web UI 可视化编辑。

设计特点：

- **流水线定义只存 Server 端**，经 Web UI 可视化编辑——repo 内没有任何配置文件。
- **单进程 Server**：Web UI、REST API、编排调度都在一个二进制里；v1 设计规模约 100 台 Agent、日千级构建。
- **Agent 全矩阵**：Linux / macOS / Windows × x86_64 / aarch64；默认宿主机直跑（零依赖），可选容器执行环境（v1 以 Docker 为主）。
- **内置可观测与安全**：构建快照永久可查、日志流式回放；项目级三档角色 + 全局管理员、会话 + PAT 双通道；机密加密落库、安全事件审计记账。

技术栈：Rust（axum：REST + SSE；tonic：gRPC 通道；sqlx + SQLite / PostgreSQL；rust-embed 内嵌前端）+ Vue 3 + Naive UI；proto 为 Agent/Server 间唯一共享契约。

`sisyphus-storage` 提供通用存储基础设施，`sisyphus-store` 提供业务仓储、迁移与一致性流程。各 package 的职责、业务组合根与测试门槛见 [存储架构](docs/architecture/storage-architecture.md)。

## Get Started

前置：Rust toolchain（vendored protoc，无需系统 protoc）；从源码构建 Server 需 Node.js ≥ 24 和 npm。

### 本地构建并启动 Server

```bash
cd sisyphus-web
npm ci                        # 首次构建或前端依赖变化后安装
cd ..
cargo run -p sisyphus-server -- --data-dir ./data
```

Server 的 Cargo 构建会自动执行 `npm run build`，前端源码或构建配置变化后会重新构建；前端构建失败会中止 Cargo 构建。debug 运行时读取 `sisyphus-web/dist`，release 编译时嵌入该目录。CI / Docker 使用预构建产物，或本地使用独立 Vite 开发服务时，可设置 `SISYPHUS_SKIP_WEB_BUILD=1` 跳过自动前端构建（PowerShell：`$env:SISYPHUS_SKIP_WEB_BUILD = '1'`；恢复自动构建：`Remove-Item Env:SISYPHUS_SKIP_WEB_BUILD`）。

首次启动自动生成 `config.toml`，进入数据库选择与 Setup。全新实例会在 Server 的专用启动输出中显示一次 Setup Token。打开 http://localhost:8080，在 Web 输入该 Token，选择 SQLite 或 PostgreSQL，然后创建首位超级管理员。两种数据库后端都提供项目、Pipeline、Agent、构建执行、产物和日志关系数据；每次构建的产物与终态日志归档共用本地目录或 S3 对象存储，运行中日志仍由 Agent 本地缓冲。重启前未完成初始化时，旧 Token 失效，以本次启动输出为准。

PostgreSQL 需事先创建数据库和非超级用户的专用应用账号，账号应拥有 `public` schema 的建表与后续迁移权限。Setup 默认验证服务端 TLS 证书及主机名；私有 CA 可填写 CA 文件路径，禁用 TLS 须显式选择。数据库密码存入受限权限的 `config.toml`，Setup 不回显密码；CLI 与环境变量覆盖文件配置且在 Setup 中只读。完成后可在同一后端轮换连接信息，Server 会校验本地与数据库的 installation ID；跨后端切换需要显式迁移。升级 PostgreSQL 前请自行备份数据库，SQLite 仍保留迁移前文件备份。

发布验收覆盖 PostgreSQL 14（当前支持范围的最低稳定主版本）和 PostgreSQL 18（最新稳定主版本）；正式发布按 PostgreSQL 上游仍支持的稳定主版本提供兼容性验证。Server 发行包同时包含 SQLite 和 PostgreSQL 驱动，Agent 发行包不携带数据库驱动。部署、备份、恢复和凭据轮换步骤见 [数据库后端运维](docs/operations/database-backend-operations.md)。

省略 `--data-dir` 时，Server 先读取非空的 `SISYPHUS_DATA_DIR`，否则使用当前工作目录下的 `./data`；显式 `--data-dir` 始终优先。Setup 验证 Token 后会显示本次启动生效的数据目录、本地产物目录和主密钥路径及来源。这些启动路径在 Web 中只读；修改参数、环境变量或 `config.toml` 中的主密钥路径后需重启 Server。环境变量不会写入 `config.toml`。Agent 和项目在登录后的管理页面创建。

### 接入一台构建机（Agent）

在 Web UI「构建机」页建条目并签发一次性注册码，在构建机上运行：

```bash
sisyphus-agent --server-url http://<server>:50051 --api-url http://<server>:8080 --reg-key sisa_reg_xxx
```

注册成功后 token 落盘，Agent 常驻领取任务。

日志归档失败恢复、缓冲容量保护、永久丢失审计与独立保留期配置见 [日志归档运维](docs/operations/log-archive-operations.md)。
存储备份、恢复前检查和自托管 S3 生命周期约束见 [存储备份与一致性检查](docs/operations/storage-operations.md)。

### 前端开发

```bash
cd sisyphus-web
npm ci
npm run dev    # http://localhost:5173，/api 代理到本机 Server 8080
```

质量门：`npm run check`（typecheck + vitest + i18n 对账），`npm run build && npm run smoke`（headless 冒烟）。

### Docker 镜像

**从源码构建**（多阶段：前端产物 → server release 编译 → debian-slim runtime，内嵌 git/subversion 供 SCM 探测，非 root）：

```bash
docker build -t sisyphus-server .
```

**运行并完成首次 Setup**：

```bash
# 常驻（8080 = REST + Web UI）
docker run -d --name sisyphus-server -p 8080:8080 -v ./data:/data sisyphus-server
docker logs sisyphus-server  # 从启动输出读取 Setup Token
```

随后打开 Web Setup 输入 Token 并创建首位超级管理员。

镜像默认设置 `SISYPHUS_DATA_DIR=/data`，所以挂载 `/data` 即可持久化；可通过 `-e SISYPHUS_DATA_DIR=/other -v ./data:/other` 覆盖。显式传入 `--data-dir` 时仍由 CLI 优先。更改容器数据目录前应先停止 Server，并同步调整卷挂载；Setup 不会迁移已有 SQLite 或本地产物。

官方镜像 `ghcr.io/godreach/sisyphus-server:latest` 为 linux/amd64 + arm64 多架构 manifest（由 release 工作流在各平台原生构建）；本地 `docker build` 产单架构镜像。需要远端 Agent 经 gRPC 接入时，覆盖 `SISYPHUS_GRPC_ADDR=0.0.0.0:50051` 并发布 50051 端口——完整示例见 [examples/docker-compose.yml](examples/docker-compose.yml)。

### 测试

```bash
cargo test --workspace
```

### 开发 API 文档

Swagger UI 默认不参与产品构建。开发时显式启用 `dev-docs`：

```bash
cargo run -p sisyphus-server --features dev-docs -- --data-dir ./data
```

debug 构建可访问 `/swagger-ui/` 与 `/api-docs/openapi.json`；release 构建始终不挂载这些文档路由。OpenAPI 生成与快照测试在默认构建中仍可使用。正式发布使用 `cargo build --release -p sisyphus-server --no-default-features`；Docker 与发布工作流已采用此约定。完整范围见 [开发文档构建 spec](docs/specs/server-dev-docs-feature.md)。

## Contributing

环境前置、质量门、提交规范与 PR 流程见 [CONTRIBUTING.md](CONTRIBUTING.md)。

## License

[MIT](LICENSE)
