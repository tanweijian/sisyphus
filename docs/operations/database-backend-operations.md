# SQLite 与 PostgreSQL 后端运维

Sisyphus 的关系数据后端在首次 Setup 时选择，初始化后类型固定。修改同一后端的地址或凭据需要重启 Server；SQLite 与 PostgreSQL 之间没有隐式迁移。

## PostgreSQL 准备

部署者需要预先创建专用数据库和连接账号。普通账号与超级用户均可使用，账号须在 `public` schema 拥有日常读写和前向迁移所需的建表、索引和修改表权限。Server 验证实际迁移权限，不按账号是否为超级用户拒绝连接，也不创建数据库、角色或扩展。

Setup 将 PostgreSQL 配置拆成主机、端口、数据库、账号、密码、TLS 和可选 CA 文件。TLS 默认 `verify-full`，只有明确配置 `disable` 才会关闭证书和主机名校验。密码写入配置目录下权限受限的 `config.toml`，不会出现在 Setup 响应、日志或调试输出中；CLI 和 `SISYPHUS_` 环境变量覆盖项在 Setup 中只读。

数据库步骤完成连接、TLS、schema 权限检查和业务迁移后才开放高级设置与管理员创建。连接、迁移或配置保存失败时留在数据库步骤，可修正重试，不创建 SQLite 兜底库。准备成功即持有数据库实例锁，并绑定本地与数据库安装身份；管理员尚未创建时也不能由其他 Server 接管。

数据库就绪后中断，重启使用本次启动的新 Setup Token 继续管理员创建，旧 Token 和授权失效。完成首建后，同一进程使用引导保存的设置启用业务与调度，直接进入登录页，无需手动重启。数据目录中的 `installation.prepared` 表示已绑定数据库，`installation.complete` 是完成后的本地恢复标记；完成状态以数据库中的单向首建状态为准，不能通过删除本地标记重新开放 Setup。

## 备份与恢复

- PostgreSQL 的备份和恢复由部署者负责。每次 Server 升级或 PostgreSQL 大版本升级前，先使用部署方的备份工具完成可恢复性验证；升级失败时停止 Server，恢复数据库后再启动，不要切换到 SQLite。
- SQLite 在应用前向迁移前自动创建 `data/backups/<timestamp>/sisyphus.db` 一致性快照。生产备份应分别保存配置目录中的 `config.toml`，以及数据目录中的 `sisyphus.db`、`master.key`、安装身份、`artifacts/`、日志归档目录和未确认的 Agent 日志缓冲。
- 选择 PostgreSQL 不会把主密钥、配置、本地产物或日志正文写入数据库。启用 S3 时，数据库只保存对象元数据和引用，S3 bucket 需要单独备份并保留生命周期规则。
- 恢复后先保持 Agent 和调度停止，调用管理员的 `GET /api/v1/storage/consistency`（可选 `deep_hash=true`）检查关系元数据与本地/S3 正文，再恢复流水线。

## 单实例与身份

每个数据目录只允许一个 Server 进程。SQLite 使用数据目录锁文件；PostgreSQL 使用数据库会话级 advisory lock。第二个进程会在启动时退出，不会切换后端或消费同一实例的数据。Server 同时比较本地 `installation.id` 与 PostgreSQL `instance_identity`，误连空库或其他安装会拒绝启动。

## 版本范围

每个发布版本验证 PostgreSQL 支持范围内的最低和最新稳定主版本。当前 CI 矩阵为 PostgreSQL 14 和 18；发布说明会记录后续版本变化。过期主版本可能继续工作，但不属于兼容性验收范围。

## 原地升级与 package 边界

升级仍是替换 Server 二进制后重启。storage 执行类型化连接、迁移和 SQLite 备份；store 提供业务迁移集合，并在 PostgreSQL 迁移前检查安装身份。旧迁移的版本、内容和校验和不变，无需转库或搬迁对象。升级前按上述步骤备份；重启后验证既有用户、Pipeline、Build、Artifact、Log Archive 和升级包引用可读，再恢复调度。package 拆分不增加部署服务或发行文件，Server 仍为单二进制，Agent 不引入数据库依赖。详见 [存储架构](../architecture/storage-architecture.md)。
