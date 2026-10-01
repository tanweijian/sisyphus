# futures 默认 features 精简

Issue：[#203](https://github.com/Godreach/sisyphus/issues/203)。

## 动机与范围

仓库使用 futures 的 StreamExt、BoxStream、流构造和 join_all，异步任务由 Tokio 驱动。直接 futures 声明的默认 executor 未发现调用。只调整 workspace futures features，保留锁定版本与现有调用；数据库功能及运行时不变。

## 实施

- 将 workspace futures 设置为 `default-features = false`，显式保留 `std`、`async-await`。Agent、Server、Storage、Store 继续继承 workspace 声明。
- 保留流式上传/下载、并发组合、日志归档、SSE 等既有行为，不替换异步库，不新增 executor、配置或抽象。
- 允许 SQLx SQLite 保留其直接依赖的 futures-executor；不得为了删包改变数据库驱动。
- 本次只是可逆的 feature 配置整理，用本 spec 记录即可，不新增 ADR。

## 验收

1. 修改前后分别记录 Server、Agent 六个发布目标的 normal/build 图；独立 Agent 图不含 futures-executor，Server 因 SQLx SQLite 继续包含它。不可用 workspace 合并图代替独立 Agent 图。
2. 独立 Agent 和完整 workspace 编译通过，Agent 流式产物上传/下载、日志归档、Server SSE 和并发查询相关既有测试通过。无需新增镜像配置的测试。
3. workspace tests、仓库必需 clippy、codegen check、fmt 与 dev-docs 测试/clippy 通过。本地 Windows Server/Agent release 构建通过；未执行的 PostgreSQL 条件用例及远端原生 CI 如实标注。
4. Cargo.lock 仅允许由 feature 变化引起的依赖边变化，保留外部包版本不得升级。分别报告二进制包数和 lockfile 数量；不承诺 Server、lockfile、体积或编译速度减少。

## 依据

锁定版 futures 0.3.34 的 manifest 默认启用 `std`、`async-await`、`executor`；源码审计未发现仓库调用 futures executor。[官方文档](https://docs.rs/futures/latest/futures/)将内置 executor 列为独立 feature。当前反向依赖图确认 SQLx SQLite 直接依赖 futures-executor，因此它仍应留在 Server 和锁文件中。
