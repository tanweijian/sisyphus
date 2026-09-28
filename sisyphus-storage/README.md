# sisyphus-storage

Server 的存储基础设施 crate。#177 先把数据库连接、迁移运行能力与业务迁移集合分离；其余业务仓储在后续阶段迁移，当前保留过渡入口：

| 模块 | 内容 |
| --- | --- |
| `bundle.rs` | Server 存储组合根与首次初始化的后端中立仓储/事务接口 |
| `sqlite/` | SQLite 连接池、PRAGMA、迁移前备份及过渡查询实现 |
| `projects/`、`execution/`、`agents/` | 项目、构建、Agent 的业务类型及仓储入口 |
| `artifacts/`、`logs/` | 产物与日志的业务接口；SQLite 元数据实现位于 `sqlite/` |
| `security/` | 凭据哈希与加密；用户、会话、令牌及审计的 SQLite 实现位于 `sqlite/` |
| `maintenance/` | 清理和一致性检查的业务类型；SQLite 查询位于 `sqlite/` |
| `object_store/` | S3 配置、客户端与对象键；SQLite 后端身份查询位于 `sqlite/` |

`sisyphus-server` 负责配置合并、路径选择、授权与编排。生产启动通过 `sisyphus-persistence` 装配 SQLite 或 PostgreSQL；persistence 传入已发布业务迁移集合，storage 负责连接、执行迁移以及 SQLite 迁移前备份。旧 `StoreBundle` 与 `PgStore` 暂供其他业务路径使用。分层工作见 [#176](https://github.com/Godreach/sisyphus/issues/176)。

业务迁移 SQL 位于 `../sisyphus-persistence/src/{sqlite,postgres}/migrations/`，保持原有版本、内容和校验和。Server 在 `store`、`storage`、`logs`、`secrets` 下暂提供旧路径兼容导出。运行 `cargo test -p sisyphus-storage` 检查基础设施和过渡仓储，运行 `cargo test -p sisyphus-persistence` 检查新组合入口。
