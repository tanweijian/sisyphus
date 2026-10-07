# 存储备份、恢复与一致性检查

关系数据库后端（PostgreSQL 备份、SQLite 迁移备份、单实例锁和凭据轮换）见
[SQLite 与 PostgreSQL 后端运维](database-backend-operations.md)。本文继续说明
本地/S3 产物与日志正文的一致性检查。

## 产物上传限额与分段参数

全局管理员通过实例设置页或 `GET/PUT /api/v1/config/artifact-transfer` 管理六项参数。
PUT 必须提供整组字段，单位均为整数字节；未知字段、缺少字段和非法组合返回 422，
保存或审计失败会回滚整组变更。仅更新这组列，不覆盖注册、metrics、SMTP 或存储设置。
响应中的 `saved` 是下次启动值，`effective` 是当前传输快照；`pending_restart` 标识差异字段。
运行期间保存不影响上传和复制，重启读取最新保存值后差异消失；恢复到当前值也会消除提示。

| 字段 | 默认值 | 范围 |
| --- | --- | --- |
| `single_file_limit` | 10 GiB | 1 字节至 5 TiB，且不大于单任务限额 |
| `task_limit` | 20 GiB | 1 至 9007199254740991 字节（JSON 安全整数） |
| `multipart_threshold` | 100 MiB | 1 字节至 5 GiB，达到阈值采用 multipart |
| `multipart_part_size` | 64 MiB | 5 MiB 至 5 GiB |
| `copy_object_limit` | 5 GiB | 1 字节至 5 GiB，超过边界采用 multipart copy |
| `copy_part_size` | 512 MiB | 5 MiB 至 5 GiB |

本地上传在流式写入时执行单文件及同任务 attempt 合计配额；S3 在签发上传许可及
完成发布时执行相同配额。分片大小仍会按 S3 最多 10000 片的约束自动放大。
配置文件不再接受原有六个 GiB/MiB 传输字段；没有 CLI、环境变量覆盖或旧值导入。

Sisyphus 的关系元数据和对象存储 bucket 是同一份制品/日志目录的两部分，
必须成对备份。SQLite 部署备份数据目录中的 `sisyphus.db`（使用 SQLite 在线
backup/VACUUM 语义，不要只复制运行中的 `-wal`）；PostgreSQL 部署备份外部数据库。
两种部署还需备份 `master.key`、旧本地产物
目录 `artifacts/`、日志归档目录，以及仍持有未确认正文的 Agent 日志缓冲目录。
S3 两项凭据加密保存在关系数据库的实例设置中，解密依赖 `master.key`，须成对备份。
配置文件中的数据库凭据、S3 自定义 CA 文件和自托管 bucket 也应按部署方策略备份。

## 构建存储配置

首次 Setup 的高级设置可跳过，也可配置 S3 并明确选择新构建共同后端。默认始终为
`local`，配置 S3 连接不改变该默认值；选择 `s3` 必须先验证完整连接和既有 bucket。
连接、TLS CA、两项凭据及共同后端都随首位管理员创建在数据库事务中保存，首次
启用即生效，无需重启。Server 不把这组设置写入 `config.toml`。

全局管理员在「实例设置 → 构建数据存储」管理这组设置。两项凭据仅可写入，留空
保留已保存值，填写则替换；GET、错误和审计均不回显。连接测试验证草稿，不保存。
保存失败时全部回滚；成功后显示已保存值、当前生效值及待重启状态。运行中的客户端
与新构建默认保持启动快照，重启 Server 后采用数据库中的设置。已有构建和重跑继续
使用固定后端，历史内容不迁移，S3 故障不回退到本地。存在 S3 构建或对象引用时，
拒绝清除连接及更换 endpoint、region、bucket、prefix；凭据和 CA 可轮换。
当前共同后端为 S3 时，先保存本地并重启，才可在无引用时更换或清除身份；这避免
保存后、重启前按旧快照创建的构建引用失效。

升级部署须通过 Setup 或实例设置重新录入旧 S3 连接；本组不从文件、环境变量或 CLI
导入。旧 `[storage.s3]`、`[storage] build_data_backend` / `log_archive_backend`、
`SISYPHUS_S3_*` / `SISYPHUS_BUILD_DATA_BACKEND` / `SISYPHUS_LOG_ARCHIVE_BACKEND`
不再读取。启动前须移除这些旧文件字段，否则未知字段校验会拒绝配置；旧
`--build-data-backend` / `--log-archive-backend` 参数已移除。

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

Artifact、Log Archive、升级包的元数据、历史 key、保留期与一致性修复由 store 持有，storage 只执行 Local/S3 对象操作。升级保留本地 `artifacts/<build_id>/<name>`、既有日志归档绝对路径、`upgrade-packages/<package_name>` 与既有 S3 引用，不重新上传、不自动转换。恢复时同时保留升级包目录；不要通过更换 bucket/prefix 规避旧引用的身份检查。分层与发布门槛见 [存储架构](../architecture/storage-architecture.md)。
