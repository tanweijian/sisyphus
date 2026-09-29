# sisyphus-storage

只提供数据库与通用对象存储基础设施（[ADR-0032](../docs/adr/0032-storage-infrastructure-and-business-persistence.md)）。

| 模块 | 内容 |
| --- | --- |
| `database` / `sqlite` | 类型化 SQLite 数据库、事务、PRAGMA 基线、调用方注入迁移集合、升级前一致性备份 |
| `postgres` | PostgreSQL 连接、TLS/权限验证、通用会话 advisory lock |
| `object_store` | Local/S3 字节流、范围读取、head/list/delete、metadata；multipart 与预签名为 S3 可选能力 |

本 crate 不包含业务 SQL、业务迁移、业务 key、日志编码、安全原语或 API schema，也不读取 Server 配置。业务仓储和迁移归 `sisyphus-persistence`。依赖中的 SHA-256 用于通用对象完整性及 S3 签名，不处理密码、session、PAT 或 AEAD。

对象适配器只解释相对 key 和字节。Local 在专用暂存目录写入并原子发布；S3 使用有界 multipart。缺失对象、非法 key、拒绝访问和后端故障有独立错误。本地对象布局与 S3 key 由调用方确定，基础设施不搬迁已有对象。

运行 `cargo test -p sisyphus-storage` 验证基础设施；真实 PostgreSQL 测试需要 `SISYPHUS_TEST_POSTGRES_*`，以 `--ignored` 运行。CI 使用专用 infra 数据库，不注入业务 schema。运行 `node tools/check-storage-boundaries.mjs` 检查 package 和生产源码边界。

组合根、依赖方向及各层测试见 [存储架构](../docs/architecture/storage-architecture.md)。
