# sisyphus-persistence

业务持久化层（#177、#180、#181）拥有已发布的 SQLite 与 PostgreSQL 迁移集合，并将其注入 `sisyphus-storage`。Setup、用户、会话、PAT、审计、项目、Pipeline、成员、收藏、SCM 凭据、机密和全局 SMTP 配置的业务 SQL、行映射和事务由本 crate 持有。Server 的 SQLite API 与 Engine 使用这里的仓储；PostgreSQL 管理 API、调度和执行路径通过 BusinessManagement 取得项目业务仓储。密文由 Server 加解密，本层只保存和返回不透明字节。

迁移文件沿用已发布的版本与内容。既有 SQLite/PostgreSQL schema 无需数据转换；SQLite 的连接参数及迁移前备份和 PostgreSQL 的连接、权限检查仍由 sisyphus-storage 执行。旧 StoreBundle 与部分兼容仓储在分阶段迁移期间保留，最终由 #188 移除。

本地运行 `cargo test -p sisyphus-persistence` 和 `cargo test -p sisyphus-server --test rest_api` 验证 SQLite 与 Server 契约。真实 PostgreSQL 契约由 CI 的 PostgreSQL 14/18 矩阵运行。

产物（#184）的元数据、产物集、S3 后端身份、历史对象 key 和上传发布由本 crate 协调，正文通过 storage 的通用 Local/S3 对象接口读写。SQLite 业务组合根 `StoreBundle` 与产物删除、一致性检查也随其依赖移入这里；PostgreSQL 过渡句柄通过 `PostgresObjects` 装配业务对象仓储。

`ArtifactPublication` 在写对象前记录 pending，临时对象与最终对象核验成功后提交 ready，然后清理临时对象和 multipart 会话。对象复制成功但 ready 提交失败时，pending 元数据、临时正文与分片完成状态保留，同一 complete 请求可以重试。ready 后清理失败不会撤销发布，幂等 complete 和过期会话扫描会重试清理。数据库与对象存储没有跨系统事务。本地新上传在元数据或正文部分成功后保持 pending，并可重新上传；失败重传恢复此前的发布元数据、上传时间与保留期，原正文仍可下载。

`cargo test -p sisyphus-persistence --test artifact_contract` 验证旧 schema、旧 Local/S3 key、pending/ready、产物集和分片元数据契约。PostgreSQL 用例需要真实数据库的 `SISYPHUS_TEST_POSTGRES_*` 配置并以 `--ignored` 运行，CI 使用独立数据库执行。Server 的 `artifacts_rest`、`s3_artifacts` 测试覆盖 REST 上传/下载、完整性校验和 ready 提交失败后的重试。

Agent 升级包（#185）的名称、目标、元数据和正文协调由 `UpgradePackageStore` 持有，正文只调用 storage 的 `ObjectStore`。Server 提供以 `data/upgrade-packages/` 为根的 Local 适配器，包名仍是对象 key，既有文件无需重传。同名上传覆盖；正文成功后记录大小与摘要，删除保持元数据先删、正文尽力清理的既有行为，不提供跨系统事务。`upgrade_objects` 验证上传中断、覆盖、删除与 SQLite/PostgreSQL 契约；Server 的 `upgrade_roundtrip` 验证旧包读取、重启后的离线指令补发和完整升级闭环。

日志与终态 Log Archive（#186）的事件编码、SQLite/PostgreSQL SQL、归档索引、对象 key、pending/ready/lost 状态及 Agent 缓冲快照归本 crate。正文通过 storage 的 `ObjectStore` 写入和按范围读取；既有本地绝对路径归档仍可读取。Server 的 `logs_pipeline`、`s3_artifacts` 覆盖直播、归档发布、重试、丢失标记及后端切换；PostgreSQL 运行时测试需要 `SISYPHUS_TEST_POSTGRES_*` 配置。
