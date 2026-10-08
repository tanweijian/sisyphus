# Server 目录、数据库优先引导与实例设置最终验收

对应父规格 [#208](https://github.com/Godreach/sisyphus/issues/208)，汇总
[#209–#217 实施票](server-directories-database-first-setup-and-instance-settings-tickets.md)
的交付证据及父规格复核。九张实施票均已关闭并合入 `main`。

实施验收基线：`main` 的 `21d6a22`（#217），父规格审查范围为
`git diff d2a7092...21d6a22`，并复核本次补齐的差异。部署设计引用
[ADR-0035](../adr/0035-server-directories-and-database-first-setup.md)、
[ADR-0036](../adr/0036-database-instance-settings-snapshot.md)、
[ADR-0029](../adr/0029-persistent-setup-state.md)、
[ADR-0030](../adr/0030-sqlite-or-postgresql-database-backend.md)、
[ADR-0033](../adr/0033-bind-artifacts-and-log-archives-to-build-backend.md) 和
[ADR-0034](../adr/0034-server-application-seams.md)。

## 交付面

| 验收项 | 实施与证据 |
| --- | --- |
| systemd、Windows、Docker/Compose 的双目录、启动配置来源和权限 | [systemd 模板](../../examples/sisyphus-server.service)、[Windows 指引](../operations/service-windows.md)、[Compose 示例](../../examples/docker-compose.yml)、[Dockerfile](../../Dockerfile)。实例设置来源在示例中明确为数据库。 |
| 普通服务账号、沙箱和受限机密文件 | systemd 使用 `User/Group=sisyphus`、`ProtectSystem=strict`、`ReadWritePaths`、`NoNewPrivileges`、`UMask=0077`；Windows 使用专用普通账号 ACL；启动时配置与主密钥按 0600/受限 ACL 写入。 |
| 官方容器非 root 与持久卷 | Dockerfile 创建并使用 `sisyphus`，声明 `/config`、`/data` 卷；Compose 为两卷启用 `no-new-privileges`。重建验证步骤见 [README](../../README.md)。 |
| 平台目录、首启恢复、完成后重启、实例互斥和权限失败 | `platform_directories`、`setup_startup`、`single_instance` 使用真实 Server 子进程；目录定位失败不回退工作目录。 |
| 实例设置唯一数据库事实来源及旧来源拒绝 | `config.toml` 样例只保留启动配置；旧实例设置字段/环境变量由未知字段或不再读取路径拒绝。运行策略、SMTP、构建后端和传输限额均有独立 REST/重启契约。 |
| SQLite 与 PostgreSQL 14/18 组合验收 | SQLite 在本地 `rest_contract` 运行；CI 的 `postgres-contract-matrix` 在真实 PostgreSQL 14、18 服务执行 Setup、身份、业务隔离、实例设置、SMTP、对象存储、传输和互斥测试（见 `.github/workflows/ci.yml`）。 |
| 协议、Web 类型和 i18n | OpenAPI snapshot、Web API inventory、`npm run typecheck`、`npm test`、`npm run i18n:check`；前置票已将每组契约同步到 Web 与 mock。 |

## 已执行结果

- `platform_directories`：6 passed；`setup_startup`：3 passed、1 个 PostgreSQL 用例按环境忽略；`single_instance`：1 passed、1 个 PostgreSQL 用例按环境忽略。
- SQLite `rest_contract`：12 passed、5 个 PostgreSQL 用例按环境忽略；其中包含首建原子性、设置保存/重启生效、SMTP、S3/构建后端和传输限额契约。
- `sisyphus-web/npm run check`：65 个测试文件、521 个测试通过，i18n 对账 1031 keys 通过；`cargo test --workspace` 退出码 0。
- `docker compose -f examples/docker-compose.yml config` 通过；静态检查确认 Dockerfile 使用 `USER sisyphus`、声明 `/config`/`/data` 卷并设置两个目录环境变量，Compose 映射两个命名卷，systemd 含 `User=sisyphus`、`ProtectSystem=strict`、`ReadWritePaths` 和 `UMask=0077`。
- 最近一次包含 PostgreSQL 14/18 矩阵的完整 CI（基线 `d56db20`）成功：[CI run 37658521354](https://github.com/Godreach/sisyphus/actions/runs/37658521354)。本提交为部署文档和示例收口，未改变该矩阵中的业务代码。
- 旧实例设置来源的回归证据包括 `setup_startup::saved_settings_change_real_process_behavior_after_restart_and_ignore_old_env`、`user_admin::registration_file_override_is_rejected` 及配置未知字段测试；它们确认启动覆盖层不会写回或覆盖数据库实例设置。

## 复跑命令

```text
$env:SISYPHUS_SKIP_WEB_BUILD='1'; cargo test -p sisyphus-server --test platform_directories
$env:SISYPHUS_SKIP_WEB_BUILD='1'; cargo test -p sisyphus-server --test setup_startup
$env:SISYPHUS_SKIP_WEB_BUILD='1'; cargo test -p sisyphus-server --test single_instance
$env:SISYPHUS_SKIP_WEB_BUILD='1'; cargo test -p sisyphus-server --test rest_contract --no-default-features
cd sisyphus-web; npm run check
cargo test --workspace
```

PostgreSQL 用例需要 CI 提供的 `SISYPHUS_TEST_POSTGRES_*` 连接参数和隔离数据库，
因此默认本地测试不会伪造通过；发布门以 14/18 矩阵的真实服务结果为准。所有首启
流程都在同一 Server 进程中完成，不要求手动重启；保存需要重启的设置后，响应同时
返回 `saved`、`effective` 和 `pending_restart`，SMTP 仍按既有契约立即生效。

## 结果

部署示例、运行说明、规格索引和设计引用已收口到同一目录/数据目录模型。新安装不
兼容旧默认 `./data` 或已移除的实例设置文件/环境来源；本票不新增安装器、系统包、
数据库后端或热更新机制。

## #208 父规格复核（2026-10-08）

原有实现已覆盖九张实施票；父规格复核补齐两项：

- Setup 的路径放行、`MatchedPath` 和 HTTP 错误映射从 PostgreSQL 组合根移入
  `api/setup_isolation.rs`，由 `api::setup_router` 注入窄 Setup 应用状态。
  同进程运行时选择和既有 Router 层次保持一致，符合 ADR-0034 的 adapter 边界。
- S3 管理表单完整展示当前生效的非机密字段、寻址方式及凭据配置状态，已保存草稿
  明确标注；凭据输入保持只写。新增组件回归先因未展示生效 Region 失败，修复后
  3 个组件测试通过。Web 全套更新为 65 个测试文件、522 个测试，i18n 为 1032 keys。

### Standards

原发现 1 项：Setup HTTP 中间件越过 ADR-0034 规定的 adapter 边界。已按上述最小迁移
修复，独立审查者复核后剩余 0 项；未发现额外实质代码 smell。

### Spec

原发现 1 项：S3 页面未完整展示当前生效的 Region、寻址方式、CA 路径与凭据状态。
已补齐并添加公开组件行为回归，独立审查者复核后剩余 0 项。复核未发现有证据支持的
范围蔓延或跨子票后端行为错误。

两轴合计：Standards 1 项已修、0 项剩余；Spec 1 项已修、0 项剩余。
源码审查与测试执行分开记录；未把只读审查视为真实 PostgreSQL 验证。

本次补齐后的本地验收：

- `cargo check -p sisyphus-server` 通过；`cargo test --workspace` 为 804 passed、
  0 failed、23 ignored（含需要独立 PostgreSQL 或 Docker 环境的用例）。
  平台目录 6 passed、首启 3 passed、单实例 1 passed、SQLite REST 12 passed。
- `cargo clippy -p sisyphus-server --all-targets --features dev-docs -- -D warnings`、
  `cargo fmt --all -- --check`、`git diff --check` 通过。
- `cargo test -p sisyphus-server --features dev-docs --test rest_api --test static_web
  --test rest_contract --test openapi_snapshot` 为 28 passed、0 failed、5 ignored；
  覆盖开发文档路由、未知 API 的 JSON 404、静态资源与共享 Setup 契约。
- Web `npm run check`、`npm run build` 通过；`cargo run -p sisyphus-codegen -- check`
  对账 4 个生成文件通过；`docker compose -f examples/docker-compose.yml config --quiet` 通过。
- 实施基线 `21d6a22` 的 [CI run 37728614517](https://github.com/Godreach/sisyphus/actions/runs/37728614517)
  中，PostgreSQL 14/18 矩阵、Linux/Windows 平台目录与首启、前端 jobs 均已通过。
  此证据对应原实施基线；本次两项补齐未另行运行本地真实 PostgreSQL。
