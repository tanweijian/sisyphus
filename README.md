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
cargo run -p sisyphus-server
```

Cargo package 为 `sisyphus-server`，构建输出的可执行文件为 `sisyphus`（Windows 为 `sisyphus.exe`）。

Server 的 Cargo 构建会自动执行 `npm run build`，前端源码或构建配置变化后会重新构建；前端构建失败会中止 Cargo 构建。debug 运行时读取 `sisyphus-web/dist`，release 编译时嵌入该目录。CI / Docker 使用预构建产物，或本地使用独立 Vite 开发服务时，可设置 `SISYPHUS_SKIP_WEB_BUILD=1` 跳过自动前端构建（PowerShell：`$env:SISYPHUS_SKIP_WEB_BUILD = '1'`；恢复自动构建：`Remove-Item Env:SISYPHUS_SKIP_WEB_BUILD`）。

首次启动自动生成 `config.toml`，进入数据库选择与 Setup。全新实例会在 Server 的专用启动输出中显示一次 Setup Token。打开 http://localhost:8080，在 Web 输入该 Token，先选择并初始化 SQLite 或 PostgreSQL，成功后可跳过高级设置，再创建首位超级管理员并直接登录，无需手动重启。数据库就绪后中断，下次启动验证新 Token 即可继续剩余引导。两种数据库后端都提供项目、Pipeline、Agent、构建执行、产物和日志关系数据；每次构建的产物与终态日志归档共用本地目录或 S3 对象存储，运行中日志仍由 Agent 本地缓冲。重启前未完成初始化时，旧 Token 失效，以本次启动输出为准。

PostgreSQL 需事先创建数据库和连接账号，账号应拥有 `public` schema 的建表与后续迁移权限，普通账号与超级用户均可使用。Setup 默认验证服务端 TLS 证书及主机名；私有 CA 可填写 CA 文件路径，禁用 TLS 须显式选择。数据库密码存入受限权限的 `config.toml`，Setup 不回显密码；CLI 与环境变量覆盖文件配置且在 Setup 中只读。完成后可在同一后端轮换连接信息，Server 会校验本地与数据库的 installation ID；跨后端切换需要显式迁移。升级 PostgreSQL 前请自行备份数据库，SQLite 仍保留迁移前文件备份。

发布验收覆盖 PostgreSQL 14（当前支持范围的最低稳定主版本）和 PostgreSQL 18（最新稳定主版本）；正式发布按 PostgreSQL 上游仍支持的稳定主版本提供兼容性验证。Server 发行包同时包含 SQLite 和 PostgreSQL 驱动，Agent 发行包不携带数据库驱动。部署、备份、恢复和凭据轮换步骤见 [数据库后端运维](docs/operations/database-backend-operations.md)。

Server 自动分别定位配置目录与数据目录，默认位置不依赖工作目录，也不根据 root 身份切换：

| 平台 | 配置目录 | 数据目录 |
| --- | --- | --- |
| Linux | `$XDG_CONFIG_HOME/sisyphus`，未设置或为空时为 `$HOME/.config/sisyphus` | `$XDG_DATA_HOME/sisyphus`，未设置或为空时为 `$HOME/.local/share/sisyphus` |
| Windows | `%LOCALAPPDATA%\sisyphus\config` | `%LOCALAPPDATA%\sisyphus\data` |

两个目录分别遵循显式 `--config-dir` / `--data-dir` > 非空 `SISYPHUS_CONFIG_DIR` / `SISYPHUS_DATA_DIR` > 平台默认值。空 CLI 值报错，空白环境变量忽略；目录覆盖项的相对路径统一以启动工作目录为基准，平台用户目录变量须为绝对路径，缺失或非法时明确失败。启动时检查目录的创建、写入及原子替换权限，失败不会创建工作目录中的兜底实例，也不探测或迁移旧 `./data`。

`config.toml` 及首次 Setup 保存的数据库连接参数位于配置目录；主密钥、SQLite、安装身份、对象正文、升级包、备份与实例锁位于数据目录。相对主密钥路径仍以数据目录为基准。Setup 不要求确认本地路径，目录由启动配置确定；改变启动路径需要重启，环境变量不会写回配置文件。Agent 和项目在登录后的管理页面创建。

系统服务应显式覆盖两个目录，并预先为普通服务账号授予读写权限，见 [systemd 模板](examples/sisyphus-server.service) 与 [Windows 目录和权限示例](docs/operations/service-windows.md)。

用户自注册（默认关闭）与 `/metrics` 鉴权（默认开启）由全局管理员在用户菜单的「实例设置」中管理，保存到当前数据库。页面同时显示已保存值、当前进程生效值及待重启差异；保存后重启 Server 才改变实际行为。升级前请从 `config.toml` 移除 `[auth] registration_enabled` 和 `[metrics]` 段；这两项旧 CLI 参数已移除，旧环境变量不再读取。

产物单文件/单任务发布限额及 S3 multipart/copy 参数也在「实例设置」中独立保存，重启生效。默认分别为 10 GiB、20 GiB、100 MiB 上传阈值、64 MiB 上传分片、5 GiB CopyObject 边界和 512 MiB 复制分片；本地与 S3 上传均执行配额。`[storage]` 中原有的 `artifact_single_file_limit_gib`、`artifact_task_limit_gib`、`multipart_threshold_mib`、`multipart_part_size_mib`、`copy_object_limit_mib`、`copy_part_size_mib` 已移除，旧字段会导致启动校验失败，旧值不导入。管理契约见 [存储运维](docs/operations/storage-operations.md)。

### 接入一台构建机（Agent）

在 Web UI「构建机」页建条目并签发一次性注册码，在构建机上运行：

```bash
sisyphus-agent --server-url http://<server>:50051 --api-url http://<server>:8080 --reg-key sisa_reg_xxx
```

注册成功后 token 落盘，Agent 常驻领取任务。

日志归档失败恢复、缓冲容量保护、永久丢失审计与独立保留期配置见 [日志归档运维](docs/operations/log-archive-operations.md)。
S3 连接和新构建共同后端在 Setup 高级设置或管理员实例设置中管理，保存在数据库中；默认本地，凭据加密且不回显。Setup 首次启用立即生效，日常保存重启后生效。升级时需重新录入旧文件或环境中的 S3 设置。配置、备份、恢复前检查和自托管 S3 生命周期约束见 [存储备份与一致性检查](docs/operations/storage-operations.md)。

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
docker build -t sisyphus .
```

**运行并完成首次 Setup**：

```bash
# 常驻（8080 = REST + Web UI）
docker run -d --name sisyphus-server -p 8080:8080 -v sisyphus-config:/config -v sisyphus-data:/data sisyphus
docker logs sisyphus-server  # 从启动输出读取 Setup Token
```

随后打开 Web Setup 输入 Token 并创建首位超级管理员。

也可在仓库根目录使用 Docker Compose 一起部署本地 Server 镜像、PostgreSQL 18 和 RustFS 对象存储：

```bash
export POSTGRES_PASSWORD='替换为你的数据库密码'
export RUSTFS_ACCESS_KEY='替换为你的对象存储访问密钥'
export RUSTFS_SECRET_KEY='替换为你的对象存储私密密钥，至少8个字符'
docker build -t sisyphus:latest .
docker compose up -d
docker compose logs server  # 从启动输出读取 Setup Token
```

Compose 直接使用 PostgreSQL 镜像首次启动时创建的 `sisyphus` 超级用户和同名数据库，并等待 PostgreSQL 健康后启动 Server。数据库仅供 Compose 网络内访问，不映射宿主机端口；Server 已通过环境变量配置 `postgres:5432` 及内部连接的 `TLS=disable`。打开 http://localhost:8080 输入 Setup Token，确认预填的 PostgreSQL 配置并完成初始化、管理员创建。数据库连接环境变量在 Web Setup 中只读。

`POSTGRES_PASSWORD` 同时用于 PostgreSQL 初始化与 Server 连接；每次执行 Compose 命令前设置该变量。PostgreSQL 仅在数据卷为空时创建账号、设置密码；已有数据库轮换密码时，需先在数据库中修改对应角色密码，再同步环境变量并重建容器。如果之前已使用独立应用账号的版本初始化数据卷，继续使用原 `sisyphus` 账号的密码即可，无需改为超级用户。PostgreSQL 18 的持久化目录按[官方镜像说明](https://github.com/docker-library/docs/blob/master/postgres/README.md#pgdata)挂载到 `/var/lib/postgresql`。

RustFS 按[官方容器部署方式](https://docs.rustfs.com/en/installation/container/docker)使用单节点和命名卷，Server 会等待其 S3 API 与控制台健康。每次执行 Compose 命令前也需设置 `RUSTFS_ACCESS_KEY`、`RUSTFS_SECRET_KEY`。打开 http://localhost:9001，使用这两项凭据登录控制台，创建私有 bucket `sisyphus`；再在 Sisyphus 的 Web Setup 高级设置或「实例设置 → 构建数据存储」中填写：

| 字段 | 值 |
| --- | --- |
| Endpoint | `http://<部署主机的 IP 或域名>:9000` |
| Region | `us-east-1` |
| Bucket | `sisyphus` |
| Path Style | 启用 |
| Access Key / Secret Key | 对应的 `RUSTFS_ACCESS_KEY` / `RUSTFS_SECRET_KEY` |

Endpoint 须同时可由 Server 容器、需要直传的 Agent 和下载浏览器访问；`rustfs:9000` 仅能在 Compose 网络内解析，`localhost:9000` 在 Server 容器内则指向 Server 自身。测试连接成功后，将新构建共同后端选择为 `s3` 并保存；首次 Setup 完成后直接生效，已初始化实例需重启 Server。仅启动 RustFS 不会更改默认的本地存储，也不会自动迁移历史构建。RustFS 的对象数据保存在 `sisyphus-rustfs` 命名卷中，备份时须与关系数据库和 Server 数据卷一起保留。

已有 SQLite 实例不能直接使用这份 PostgreSQL Compose 配置切换后端，需要先显式迁移数据；若继续使用 SQLite，应保留原部署配置。

若此前使用 `examples/docker-compose.yml` 部署，移动后需沿用原 Compose 项目名，以复用已有数据卷。例如此前使用默认项目名 `examples`，现在执行 `docker compose -p examples up -d`；若原先指定了项目名，则继续使用该名称，后续 `logs`、`down` 等命令也使用相同的 `-p` 参数。

镜像显式设置 `SISYPHUS_CONFIG_DIR=/config` 和 `SISYPHUS_DATA_DIR=/data`，两个卷均须持久化。命名卷初次挂载保留镜像内非 root 服务账号的目录所有权；使用 bind mount 时，需预先为同一账号授予两个宿主机目录的读写权限，配置目录也需支持原子替换。更改目录时同步调整对应环境变量和卷挂载，显式 CLI 优先；Setup 不迁移已有数据。

验证持久化时，在首次 Setup 完成并保存实例设置后执行 `docker compose down`（不要带 `--volumes`），再执行 `docker compose up -d`；数据库选择、安装身份、主密钥和实例设置应继续存在。Compose 部署需保留 `sisyphus-config`、`sisyphus-data`、`sisyphus-postgres` 和 `sisyphus-rustfs` 四个命名卷。若使用 `docker run`，同样保留 `sisyphus-config` 与 `sisyphus-data` 两个命名卷；删除任一卷即表示删除对应实例数据。

官方镜像 `ghcr.io/godreach/sisyphus:latest` 为 linux/amd64 + arm64 多架构 manifest（由 release 工作流在各平台原生构建）；本地 `docker build` 产单架构镜像。需要远端 Agent 经 gRPC 接入时，覆盖 `SISYPHUS_GRPC_ADDR=0.0.0.0:50051` 并发布 50051 端口——完整配置见 [docker-compose.yml](docker-compose.yml)。

镜像健康检查默认访问 `/healthz`，自动跟随 `SISYPHUS_REST_ADDR`，并将通配监听地址 `0.0.0.0` / `[::]` 转为对应的回环地址。若通过 CLI 或 `config.toml` 修改监听地址，需同时设置 `SISYPHUS_HEALTHCHECK_URL` 为容器内可访问的完整探测 URL；该变量优先于自动推导。例如监听 `0.0.0.0:8081` 时，设置 `SISYPHUS_HEALTHCHECK_URL=http://127.0.0.1:8081/healthz`，并将端口映射的容器端口同步改为 `8081`。仅修改宿主机端口（例如 `9090:8080`）无需调整健康检查。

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
