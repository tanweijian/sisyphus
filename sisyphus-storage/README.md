# sisyphus-storage

Server 的存储基础设施 crate。数据库连接、迁移运行能力与业务迁移集合已分离；项目、构建与 Agent 等业务仓储仍有过渡入口：

| 模块 | 内容 |
| --- | --- |
| `sqlite/` | SQLite 连接池、PRAGMA、迁移前备份及过渡查询实现 |
| `projects/`、`execution/`、`agents/` | 项目、构建、Agent 的业务类型及仓储入口 |
| `logs/` | 尚未迁移的日志业务接口和元数据实现 |
| `security/` | 用户、会话、令牌及审计的共享数据类型；业务 SQL 和事务位于 `sisyphus-persistence`，哈希与加密由 Server 负责 |
| `object_store/` | 通用 `ObjectStore` 对象生命周期、Local/S3 适配器；S3 分片和预签名由可选能力接口提供；日志 key 暂随日志迁移保留 |

`sisyphus-server` 负责配置合并、路径选择、授权与编排。生产启动通过 `sisyphus-persistence` 装配 SQLite 或 PostgreSQL；persistence 传入已发布业务迁移集合，storage 负责连接、执行迁移以及 SQLite 迁移前备份。`StoreBundle`、产物仓储、删除与一致性检查、S3 后端身份及产物 key 已迁入 persistence（#184）。`PgStore` 暂供剩余业务路径使用。分层工作见 [#176](https://github.com/Godreach/sisyphus/issues/176)。

业务迁移 SQL 位于 `../sisyphus-persistence/src/{sqlite,postgres}/migrations/`，保持原有版本、内容和校验和。Server 在 `store`、`storage`、`logs` 下暂提供旧路径兼容导出，并直接拥有 `auth`、`secrets` 安全原语。运行 `cargo test -p sisyphus-storage` 检查基础设施和过渡仓储，运行 `cargo test -p sisyphus-persistence` 检查新组合入口。

对象适配器解释相对 key 和字节流：`put/get/head/list/delete` 在 Local 与 S3 上使用同一接口，缺失对象、非法 key、拒绝访问和后端故障有独立错误。产物的 key 生成、预期摘要、元数据和 ready/pending 状态仍由产物层维护；Local 适配器可在发布前核验调用方提供的大小与摘要。历史本地 `artifacts/<build_id>/<name>` 布局与 S3 key 不变。Local 在对象根目录的专用暂存目录写入，再原子发布；后续写入会清理超过 7 天的中断暂存文件。S3 在流式写入时使用有界 multipart 分片。只有 S3 实现 `MultipartObjectStore` 和 `PresignedObjectStore`。

升级包名称、目标、元数据与正文协调已迁入 persistence（#185）；storage 的专用升级包文件实现已删除。升级包正文与其它对象共用 `ObjectStore` 和 Local/S3 适配器，基础设施不解释升级包业务语义。
