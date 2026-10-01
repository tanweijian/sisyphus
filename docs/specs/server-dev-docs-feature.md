# Server 开发文档构建选择

日期：2026-10-01；Issue：[#201](https://github.com/Godreach/sisyphus/issues/201)。

## 目标

Swagger UI 属于开发工具。默认产品构建不构建其资产和解包依赖；OpenAPI 契约生成、快照与公开 REST 行为保持兼容。

## 构建约定

| 构建 | 命令示例 | 文档路由 | Swagger 依赖 |
| --- | --- | --- | --- |
| 默认产品 / 本地 debug | `cargo build -p sisyphus-server` | 关闭 | 不启用 |
| 开发文档 | `cargo run -p sisyphus-server --features dev-docs -- --data-dir ./data` | 启用 | 启用 |
| 正式发布 | `cargo build --release -p sisyphus-server --no-default-features` | 关闭 | 不启用 |
| release 显式启用 dev-docs | `cargo build --release -p sisyphus-server --features dev-docs` | 仍关闭 | 启用，不用于发布 |

- `sisyphus-server` 的默认 feature 集为空；`dev-docs` 只启用可选的 `utoipa-swagger-ui`，保留 vendored 资产，构建时不下载 Swagger UI。
- 文档路由要求同时满足 `debug_assertions` 与 `feature = "dev-docs"`。开发期仍使用 `/swagger-ui` 和 `/api-docs/openapi.json`。
- `utoipa`、`api::ApiDoc` 与 OpenAPI snapshot 不受该 feature 控制；默认构建也能生成契约并执行快照守护。
- 未挂载文档路由时沿用现有 fallback：`/api-docs/openapi.json` 按 `/api` 前缀返回 JSON 404，`/swagger-ui/` 按普通未命中路径返回 SPA 入口。
- 本地开发启用命令见 README；CI 默认产品质量门照常执行，另覆盖显式开发文档的 Router、静态 Web 与快照检查及 Clippy。发布矩阵与 Docker 显式排除默认 feature。

## 验收

1. 比较 Server 正常依赖和构建依赖图，默认构建排除 Swagger 资产链，开启 dev-docs 后恢复；Cargo.lock 可以继续保留可选开发依赖，其他依赖版本不变。
2. 进程内 Router 测试验证启用开发文档时 UI、JS 资产和 OpenAPI JSON 可获取；未启用或 release 时不会返回 Swagger 内容或 OpenAPI 契约。
3. 默认与 dev-docs 两种构建的 OpenAPI 快照不漂移；既有静态 Web、平台 Router 契约通过。
4. 默认 workspace 测试、两种构建的 Clippy、fmt 及 codegen 对账通过；本地原生 release 构建并执行文档关闭契约。六平台构建由既有 CI 发布矩阵验证。
5. Standards 与 Spec 两轴审查通过，提交引用 #201；记录实测依赖图差异，不把开发锁文件数量、发布构建图和二进制体积混为一谈。

本票只调整开发文档构建选择，不裁剪 TLS/SQLx/futures、不改数据库后端、Web 源码或 REST 响应形状。
