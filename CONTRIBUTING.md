# 贡献指南

欢迎给 sisyphus 提交贡献。本文件是贡献者的单一入口——环境前置、构建/测试/lint、质量门、提交规范、PR 流程在此收口；架构决策与领域词汇另有权威来源（见文末）。

## 项目定位

sisyphus 是自托管 CI 平台（单二进制 Server + 全平台 Agent），完整定位与三大根本取舍见 [README](README.md) 的「定位」节。动手前先确认改动与既有取舍一致——架构级变更应落在 [docs/adr/](docs/adr/)。

## 环境前置

| 组件 | 版本 | 用途 |
| --- | --- | --- |
| Rust | 见 `Cargo.toml` 的 `rust-version`（当前 1.97+，edition 2024） | 全 workspace（proto/model/storage/store/server/agent/codegen） |
| sqlx-cli | 任意稳定版 | 仅改编译期 `sqlx::query!` 查询时生成 `.sqlx/` 离线校验 |
| Node + npm | 见 `sisyphus-web/package.json` 的 `engines.node`（Node 24+） | Server 自动前端构建及 `sisyphus-web/` 开发 |

Rust 工具链用 vendored protoc，无需系统 protoc（ADR-0009）。Server 构建会自动执行前端 `npm run build`；首次构建或依赖变化后先在 `sisyphus-web/` 执行 `npm ci`，无需在仓库根安装 npm 依赖。已有独立构建的 dist 或使用 Vite 开发服务、只做 Rust 检查时，可设置 `SISYPHUS_SKIP_WEB_BUILD=1`；Agent 独立构建不需要 Node。

## 构建 / 测试 / lint

```bash
cargo build --workspace                        # 构建
cargo test --workspace                         # 测试
cargo clippy --workspace -- -D warnings        # lint（警告即错）
```

Swagger 开发文档需显式启用：`cargo run -p sisyphus-server --features dev-docs -- --data-dir ./data`。默认构建不包含 Swagger 资产；release 不挂载文档路由。两种构建的验证命令见下方质量门。

数据库迁移工作流（`sqlx::migrate!` 编译期嵌入、`.sqlx/` 离线校验）与 REST 契约 / OpenAPI snapshot 守护的完整步骤见 [README](README.md) 的「开发」节——改动涉及迁移或 REST 契约时按那两节操作。

## 质量门（本地过一遍 = CI 会跑的）

CI（`.github/workflows/ci.yml`）跑这些检查；本地先过一遍省一轮 CI 红灯：

- `cargo test --workspace` —— Rust 全量测试，默认自动构建前端。设置 `SISYPHUS_SKIP_WEB_BUILD=1` 且 `sisyphus-web/dist` 未构建时，依赖前端产物的内嵌面用例（`static_web` / `web_handshake`）跳过并在输出留痕；CI 的 build-and-test 经 frontend job 注入真实 dist，这些用例始终真跑。
- `cargo clippy --workspace -- -D warnings` —— lint
- TLS provider：`cargo tree --locked -p sisyphus-server -p sisyphus-agent --edges normal,build --prefix none` 不得包含 `aws-lc-rs`、`aws-lc-sys`、`cmake`、`dunce`、`fs_extra`（CI 守护，ADR-0022）。真实回环 TLS 测试包含在 workspace tests，无需额外证书或系统信任库配置。
- `cargo run -p sisyphus-codegen -- check` —— 生成产物未漂移（model 改后未 gen 或被手改即红；需重生成跑 `cargo run -p sisyphus-codegen -- gen`）
- `cargo test -p sisyphus-server --features dev-docs --test rest_api --test static_web --test rest_contract --test openapi_snapshot` 与 `cargo clippy -p sisyphus-server --all-targets --features dev-docs -- -D warnings` —— 开发文档路由、资产、平台契约与 OpenAPI 快照；默认 workspace 测试同时守护文档关闭行为。发布构建使用 `--no-default-features`。
- 改前端时在 `sisyphus-web/` 跑 `npm ci && npm run check`（= typecheck + vitest〔含 API 清单防漂移〕+ i18n 对账），再 `npm run build` 与 `npm run smoke`（headless 15 条主路径冒烟，含 404 认证面）

测试辅助代码和素材归属各 package 的 `tests/common/` 与 `tests/fixtures/`，不通过相对路径引用其他 package 的测试文件。数据库测试使用本 package 的 `tests/common/tempdir.rs`（既有 Server 夹具从 `common::test_tempdir` 引用）；修复通用清理逻辑时需同步检查 Server、Storage、Store 三份实现。默认临时目录位于仓库内的 `target/.test-temp`；Windows 下会等待 SQLite 工作线程释放文件句柄，清理失败会报告错误。异步数据库测试使用 `#[tokio::test(flavor = "multi_thread", worker_threads = 2)]`，使 SQLx 归还连接的后台任务能在目录清理期间继续执行。夹具结构体应把目录守卫放在最后一个字段，局部变量先创建目录再创建连接；后台服务在清理目录前必须停止。不要用静态变量保存目录，否则其析构不会执行。

格式统一用 `cargo fmt --all`（仓库有 `style: cargo fmt` 提交记录）；fmt 非 CI 强制，提交前自行跑。Agent 矩阵额外在 Windows 上构建/测试 `sisyphus-agent`——agent 只依赖 proto，跨平台独立可测。

## 提交信息

提交 subject 遵循 Conventional Commits——`<type>[(<scope>)][!]: <中文描述>`，type ∈ {feat,fix,docs,chore,style,refactor,perf,test,build,ci,revert}。feat/fix 末尾惯例带票号 `（票 #NN）`，body 末 `Closes #NN`。

```bash
feat: 产物链路——存储/端点/Agent 传输/前端产物区（票 #74）
fix(web): headless 冒烟钉中文 locale——修 CI en-US 红灯
```

约定无自动强制（本地无钩子、CI 无校验），提交前请自查 subject 前缀。

完整规则、正例反例、正则见 [docs/agents/commit-messages.md](docs/agents/commit-messages.md)。

## 贡献流程

1. **开 issue**：GitHub Issues 是本仓的请求与 triage 面（PR 不作请求面，只作合并载体）。用 `gh` CLI 建议题、说明动机与方案草稿；`gh` 用法见 [docs/agents/issue-tracker.md](docs/agents/issue-tracker.md)。triage 标签见 [docs/agents/triage-labels.md](docs/agents/triage-labels.md)（`needs-triage` / `needs-info` / `ready-for-agent` / `ready-for-human` / `wontfix`）。
2. **建分支**：从 `main` 切出，命名建议 `<type>-<简述>` 或带票号（如 `feat-artifacts`、`fix/smoke-locale`）。
3. **小步提交**：每个提交一个聚焦改动，subject 合规（见上）。大改动拆成多个小提交便于评审。
4. **开 PR**：标题同提交规范；描述关联 issue（`Closes #NN`），列改动要点与验证情况。PR 应小而聚焦，一次解决一个问题。
5. **评审**：过完质量门、CI 全绿后请求评审；评审意见按新提交响应（不 squash 评审轮次，保留可追溯的修复历史）。

## 架构变更

涉及架构取舍的改动先在 [docs/adr/](docs/adr/) 起一篇 ADR（格式见既有 ADR：背景 / 决策 / 后果，必要时加「理由」），或在 PR 里讨论对既有 ADR 的修正。领域术语统一用 [CONTEXT.md](CONTEXT.md) 词汇表。

## License

贡献依 [MIT](LICENSE) 许可随项目发布。
