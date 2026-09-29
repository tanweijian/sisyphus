# 存储备份、恢复与一致性检查

关系数据库后端（PostgreSQL 备份、SQLite 迁移备份、单实例锁和凭据轮换）见
[SQLite 与 PostgreSQL 后端运维](database-backend-operations.md)。本文继续说明
本地/S3 产物与日志正文的一致性检查。

Sisyphus 的关系元数据和对象存储 bucket 是同一份制品/日志目录的两部分，
必须成对备份。SQLite 部署备份数据目录中的 `sisyphus.db`（使用 SQLite 在线
backup/VACUUM 语义，不要只复制运行中的 `-wal`）；PostgreSQL 部署备份外部数据库。
两种部署还需备份 `master.key`、旧本地产物
目录 `artifacts/`、日志归档目录，以及仍持有未确认正文的 Agent 日志缓冲目录。
配置文件中的凭据材料和自托管 S3 bucket 也应按部署方的密钥策略单独备份。

恢复顺序：先停止 Server，恢复对应的关系数据库、`master.key`、本地对象和同一 endpoint /
bucket / prefix 的对象存储；启动后先让全局管理员调用
`GET /api/v1/storage/consistency`。该检查只读列出 ready 元数据缺对象、大小或
SHA-256 异常、bucket 中未登记对象，以及上传、multipart、删除和日志归档积压。
只有显式 `?deep_hash=true` 才会读取全部正文计算哈希，检查本身不会自动修复或
删除对象。确认结果后再恢复 Agent 和流水线调度。

## 自托管 S3 约束

- endpoint 必须同时可由 Server、需要直传的 Agent 和下载浏览器访问；首版不支持
  内外双 endpoint。Server 不自动创建 bucket，也不自动安装或管理对象存储。
- bucket 生命周期规则不得删除 `artifacts/final/` 或 `logs/final/` 下仍处于
  ready 的对象；临时对象和未完成 multipart 可按部署策略设较短生命周期，但应
  保留足够的上传/重试窗口。删除与日志保留由 Server 状态和保留期驱动。
- 变更 endpoint、bucket 或 prefix 前，必须确认关系数据库中没有旧对象引用并先做
  一致性检查；已有引用会让 Server 启动拒绝不兼容的后端身份，避免把旧对象误读
  到新 bucket。

## 分层后的对象兼容

Artifact、Log Archive、升级包的元数据、历史 key、保留期与一致性修复由 persistence 持有，storage 只执行 Local/S3 对象操作。升级保留本地 `artifacts/<build_id>/<name>`、既有日志归档绝对路径、`upgrade-packages/<package_name>` 与既有 S3 引用，不重新上传、不自动转换。恢复时同时保留升级包目录；不要通过更换 bucket/prefix 规避旧引用的身份检查。分层与发布门槛见 [存储架构](../architecture/storage-architecture.md)。
