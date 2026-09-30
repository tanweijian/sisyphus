# 存储基础设施与业务持久化

[ADR-0032](../adr/0032-storage-infrastructure-and-business-persistence.md) 的最终 package 边界：

```mermaid
flowchart LR
    Config[Server 配置与目录策略] --> Storage[storage: 类型化数据库与 Local/S3 对象能力]
    Storage --> Store[store: SQL、业务迁移、仓储与对象状态]
    Store --> API[Server API / Engine / Scheduler]
    Security[Server 密码、token、主密钥与 AEAD] --> API
```

| 所有者 | 职责 | 依赖边界 |
| --- | --- | --- |
| `sisyphus-storage` | SQLite/PostgreSQL 连接、事务、调用方迁移集合、SQLite 迁移前备份、通用对象生命周期与 S3 可选能力 | 不依赖 model、proto、Server、API schema、认证、AEAD 或日志压缩库 |
| `sisyphus-store` | 业务 SQL、行类型、迁移集合、事务、对象 key、日志编码、retention、发布/删除与一致性修复 | 可依赖 model 和 storage；不依赖 proto 或 Server；hash/ciphertext 作为不透明值保存 |
| `sisyphus-server` | 配置合并、目录和主密钥策略、认证、安全原语、协议转换、API 与执行编排 | 注入 `SqliteStore` / `PostgresStore`；生产依赖与代码不接收 sqlx 连接池 |
| `sisyphus-agent` | 执行与协议客户端 | workspace 依赖只到 proto，不引入数据库、业务模型或 Server |

SQLite 进程组合根、Engine、调度器和触发器共享一个 `SqliteStore`；PostgreSQL Runtime 只有一个可切换的持久化就绪入口。连接池只在 storage/store 内装配仓储，Server 测试可以使用驱动夹具。旧 `StoreBundle`、`PgStore` 和 Server 根模块 `store/storage/logs/secrets` 兼容导出已删除。Server 的主密钥实现位于 `security`，SSE 终态事件位于 `log_events`，业务日志格式归 store。

上图表示能力注入。Server 内部的代码依赖方向为 HTTP/gRPC/后台 adapter → 应用能力模块 → store → storage；应用能力按业务名平铺在 `src/`，PostgreSQL 专属运行模块集中在 `postgres/`。两个进程组合根装配同一 `api::router`，HTTP 状态只持应用能力，后台任务不依赖 HTTP 状态。最终组合根、应用 seam 与测试边界见 [ADR-0034](../adr/0034-server-application-seams.md)。

## 数据兼容与部分成功

业务迁移文件位于 `sisyphus-store/src/{sqlite,postgres}/migrations/`。已发布版本、SQL 内容与校验和保持原样；升级不转换既有数据，不搬迁本地或 S3 对象。历史 Artifact、Log Archive 和 Agent 升级包沿用原引用和 key。

对象正文与关系元数据没有跨系统事务。store 通过 pending/ready/deleting/lost、幂等重试、删除队列和一致性报告处理部分成功。Server 提供对象适配器、配置与授权，storage 只解释 key 和字节。

## 验证门槛

- `cargo test -p sisyphus-storage`：注入迁移、事务回滚、升级前备份、Local 对象 API；PostgreSQL 基础设施契约使用独立真实数据库。
- `cargo test -p sisyphus-store`：SQLite 业务契约；CI 的 PostgreSQL 14/18 矩阵在真实服务上验证 Setup、身份、项目、构建、Agent、对象发布及历史 schema/key。
- `cargo test -p sisyphus-server`：现有 API/Engine、认证、调度、REST/gRPC、上传/下载和日志流程；真实 PostgreSQL 闭环由同一矩阵运行。

备份、恢复与升级步骤见 [数据库后端运维](../operations/database-backend-operations.md) 和 [存储运维](../operations/storage-operations.md)。
