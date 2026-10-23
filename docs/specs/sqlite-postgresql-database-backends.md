# SQLite 与 PostgreSQL 后端实施规划

状态：双后端验收测试与运维文档已补齐（#175）；PostgreSQL 14/18 的执行结果以 CI 为准。决策依据：[ADR-0030](../adr/0030-sqlite-or-postgresql-database-backend.md)。

## Problem Statement

部署者目前只能使用内置 SQLite。需要更高并发写入能力或希望单独运维关系数据的部署者，无法在初始化时选择 PostgreSQL。与此同时，Server 的 API、调度引擎和存储模块直接依赖 SQLite 连接池，业务行为与驱动类型、SQL 方言和迁移脚本绑在一起，增加第二种数据库需要先建立清晰的存储边界。

## Solution

在全新实例的 Web Setup 中让部署者选择内置 SQLite 或独立 PostgreSQL。Server 在数据库选择前以 Setup-only 状态提供初始化界面；选择后验证连接与权限、保存配置、执行对应迁移，再完成首位超级管理员创建。初始化后固定后端类型。存储组合根通过业务仓储和事务边界向 API 与 Engine 提供统一能力；SQLite 与 PostgreSQL 分别实现查询、迁移和类型映射，且保持相同业务结果。

## User Stories

1. 作为部署管理员，我希望新实例可以选择内置 SQLite，以便无需另行安装数据库服务即可运行 Sisyphus。
2. 作为部署管理员，我希望新实例可以选择 PostgreSQL，以便将关系数据交给独立数据库服务处理并获得更高的并发写入能力。
3. 作为部署管理员，我希望通过经过校验的独立字段填写 PostgreSQL 连接信息，以便无需手动拼接连接字符串。
4. 作为部署管理员，我希望 Setup 检查数据库可达性、身份验证、TLS 信任和迁移权限，以便在初始化实例前发现数据库问题。
5. 作为部署管理员，我希望 PostgreSQL 默认验证 TLS 服务端证书，并支持配置受信任 CA，以便保护凭据和数据库流量。
6. 作为部署管理员，我希望 Setup 验证并保存数据库选择、应用迁移后再创建首位管理员，以便新实例只在数据库准备好后完成初始化。
7. 作为部署管理员，我希望连接或迁移失败后仍可重试 Setup，以便修正配置而不会意外在另一数据库中创建实例。
8. 作为部署管理员，我希望为 Sisyphus 提供专用 PostgreSQL 数据库和应用账号，以便程序无需数据库超级用户权限。
9. 作为部署管理员，我希望应用账号只拥有日常操作和 schema 迁移所需权限，以便限制程序凭据的影响范围。
10. 作为部署管理员，我希望数据库密码受本地配置文件权限保护且在 Setup 中脱敏，以便凭据不泄露到界面或日志。
11. 作为自动化部署者，我希望 CLI 和环境变量覆盖 `config.toml` 并在 Setup 中只读展示，以便部署配置具有明确优先级。
12. 作为现有 SQLite 实例的运维者，我希望未显式选择后端的升级继续使用既有 SQLite 数据库，以便升级不会遗失或搁置实例数据。
13. 作为现有 SQLite 实例的运维者，我希望显式配置 PostgreSQL 且检测到旧 SQLite 数据时得到迁移提示并停止启动，以便系统不会静默启动空实例或形成数据分叉。
14. 作为实例管理员，我希望初始化完成后固定数据库后端类型，以便修改连接配置不会被误认为数据迁移。
15. 作为实例管理员，我希望可以在同一数据库后端内轮换凭据或调整地址，以便维护数据库连接而无需重建实例。
16. 作为实例管理员，我希望 Server 校验本地数据目录与数据库中的实例身份，以便误连到空数据库或其他实例时安全失败。
17. 作为 Sisyphus 用户，我希望构建调度、授权、初始化事务和审计行为在 SQLite 与 PostgreSQL 下保持一致，以便数据库选择不改变产品语义。
18. 作为 Sisyphus 运维者，我希望正式启动时数据库故障直接阻止服务运行且不切换后端，以便服务不会把数据写入非预期数据库。
19. 作为 PostgreSQL 运维者，我希望 Server 升级时自动执行向前迁移，以便常规二进制升级无需手工执行 SQL。
20. 作为 PostgreSQL 运维者，我希望部署文档要求升级前备份数据库，以便迁移或升级失败时可以恢复外部数据库。
21. 作为 SQLite 运维者，我希望继续获得自动的迁移前数据库文件备份，以便保留现有单文件恢复体验。
22. 作为 Sisyphus 运维者，我希望每个 Server 发布物都包含两个数据库驱动，以便单个二进制能使用 Setup 中选择的后端。
23. 作为运维者，我希望同一实例数据库拒绝第二个 Server 进程，以便两个进程内调度器不会重复派发任务。
24. 作为 PostgreSQL 运维者，我希望支持范围跟随上游仍维护的稳定主版本，以便 Sisyphus 不要求使用停止维护的数据库版本。
25. 作为使用本地或 S3 产物及日志存储的运维者，我希望数据库选择只影响关系数据，以便不会意外迁移文件或改变对象存储行为。

## Implementation Decisions

- Support embedded SQLite and external PostgreSQL for the first release with both drivers included in all Server artifacts. Agent artifacts have no database driver.
- Before database selection, start only the setup-facing service surface. After successful selection and connection validation, persist configuration, initialize the selected backend, apply schema migrations, and continue the first-run flow.
- Represent PostgreSQL configuration as separate host, port, database, account, password, TLS, and optional trusted-CA fields. Verify certificates by default. Persist editable credentials in a permission-restricted `config.toml`; never return passwords in Setup responses or logs.
- Preserve configuration precedence: CLI, environment variables, `config.toml`, then defaults. Values supplied by CLI or environment variables are read-only in Setup.
- Require PostgreSQL deployments to prepare a dedicated database and connection account with schema DDL rights sufficient for automatic migrations. Both non-superuser and superuser accounts are accepted; Setup validates actual schema privileges.
- Verify connection and required privileges without leaving probe data. Persist the selected settings only after connection validation; keep Setup available and allow correction/retry when migration fails. Do not mark the instance initialized until its normal first-administrator transaction commits.
- Preserve legacy behavior: an existing SQLite database without an explicit backend setting continues as SQLite. A new installation offers backend selection. Explicit PostgreSQL configuration combined with un-migrated SQLite data fails with a migration-required error.
- Keep backend type immutable after initialization. Permit endpoint and credential changes within the same backend; persist and compare an installation identity in the local data directory and database before serving normal traffic. A change from SQLite to PostgreSQL or the reverse requires a future explicit migration tool.
- Automatically apply forward migrations at startup. SQLite keeps automatic file backup before migration; PostgreSQL backup and restore remain the operator's responsibility. A normal startup connection or migration failure is fatal and never triggers fallback.
- Introduce a backend factory at the Server composition root that constructs a `StoreBundle` of business repositories and transaction capabilities. Inject that bundle into REST state and the Engine. Backend adapters own concrete pools, SQL, row/type mappings, and migration sets; domain, API, scheduling, and business rules do not expose driver-specific types. Do not use a runtime-generic SQL driver as a substitute for backend-specific SQL and migrations.
- Preserve transaction-level invariants, including first administrator creation with its audit event and initialized marker, build numbering and state transitions, authorization checks, deletion state, and artifact/log metadata publication.
- Keep one active Server process per instance. Enforce an instance lock for PostgreSQL and equivalent process-level protection for SQLite. PostgreSQL does not add Server clustering or high availability.
- Keep the local data directory, local artifact/log archive storage, master key, and S3 configuration independent of relational backend selection.
- Support PostgreSQL stable major versions still supported upstream at each Sisyphus release. Test the oldest in-range and latest stable major for that release.

## Testing Decisions

- Tests assert observable behavior and invariants through the highest shared seam; they do not assert SQL text, pool implementation details, or internal adapter structure.
- Build a backend-neutral storage contract suite and run the same contract against SQLite and PostgreSQL. Cover persistence, uniqueness, foreign-key behavior, transaction atomicity, concurrent build numbering/state changes, identity checks, and forward migration behavior.
- Test first-run behavior through Setup integration tests: backend selection, connection/TLS/permission validation, configuration precedence and masking, successful migration, failure and retry, no fallback, and atomic first-administrator creation.
- Test upgrade behavior with an existing SQLite database and with a PostgreSQL database at a prior supported schema version. Confirm explicit PostgreSQL selection refuses an un-migrated legacy SQLite data directory.
- Test server exclusivity for both backends by starting two server instances against the same installation identity and verifying the second is rejected.
- Run PostgreSQL integration tests against real supported PostgreSQL services in CI, including the lowest supported stable major and latest stable major; mocks do not establish dialect or transaction compatibility.
- Prior art: store modules already create isolated SQLite fixtures for repository tests, and API tests assemble `AppState` and exercise the router. Extend these patterns behind the shared storage contract and Setup composition boundary.

## Out of Scope

- MySQL, MariaDB, MongoDB, or other database backends.
- Live backend switching, automatic SQLite-to-PostgreSQL data migration, and a cross-backend migration utility.
- Multi-Server scheduling, Server clustering, database-based distributed scheduling, or high availability.
- Automatic PostgreSQL database or role creation by Server, or automated PostgreSQL backup/restore.
- Moving local files, artifacts, log archive bodies, or master keys into PostgreSQL.
- Changing artifact, log archive, S3, or retention behavior as a consequence of database selection.

## Further Notes

This spec implements [ADR-0030](../adr/0030-sqlite-or-postgresql-database-backend.md), which partially supersedes [ADR-0004](../adr/0004-sqlite-sqlx-local-artifacts.md) and revises the SQLite-only migration-backup assumption in [ADR-0010](../adr/0010-v1-release-form-and-installation-experience.md). The implementation is covered by the shared setup contract, PostgreSQL 14/18 CI matrix, and release driver-boundary checks described in [数据库后端运维](../operations/database-backend-operations.md).
