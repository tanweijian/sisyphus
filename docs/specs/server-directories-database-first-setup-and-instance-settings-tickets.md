# #208 实施票与依赖

状态：2026-10-06 已按用户确认的拆分发布。父规格：[Godreach/sisyphus#208](https://github.com/Godreach/sisyphus/issues/208)；[本地完整规格](server-directories-database-first-setup-and-instance-settings.md)。

9 张票均标记 `ready-for-agent`，通过票正文引用父规格；11 条直接阻塞关系已建立为 GitHub 原生 issue dependencies。正文、标题、标签及阻塞关系已逐票核对，父规格的正文、标题、状态和标签保持不变。

| 实施票 | 完整交付 | 直接阻塞项 |
| --- | --- | --- |
| [#209：平台配置目录与数据目录](https://github.com/Godreach/sisyphus/issues/209) | 平台默认目录、独立覆盖、权限检查、文件落点及部署配置 | 无，可立即开始 |
| [#210：实例设置最小闭环](https://github.com/Godreach/sisyphus/issues/210) | 注册开关与 metrics 鉴权的单行设置表、API、Web 管理及重启生效 | 无，可立即开始 |
| [#211：SQLite 数据库优先引导](https://github.com/Godreach/sisyphus/issues/211) | 先准备数据库、原子首建、中断恢复、同一进程启用业务并登录 | #209、#210 |
| [#212：PostgreSQL 数据库优先引导](https://github.com/Godreach/sisyphus/issues/212) | 接入同一生命周期，完成连接/TLS/权限验证、失败重试与恢复 | #211 |
| [#213：SMTP 统一入库](https://github.com/Godreach/sisyphus/issues/213) | SMTP 收口到实例设置表，凭据加密、Web 管理及立即生效 | #210 |
| [#214：运行策略与保留期入库](https://github.com/Godreach/sisyphus/issues/214) | 调度默认值、保留期管理、首次高级设置及运行期间重启生效 | #211 |
| [#215：S3 与构建数据存储后端入库](https://github.com/Godreach/sisyphus/issues/215) | 高级设置、凭据管理、连接及身份验证，保持构建后端固定 | #212 |
| [#216：上传限额与分段参数入库](https://github.com/Godreach/sisyphus/issues/216) | 类型化传输设置、Web 管理、校验及实际传输验证重启生效 | #210 |
| [#217：部署闭环与规格验收](https://github.com/Godreach/sisyphus/issues/217) | 服务/容器示例、持久化及权限部署闭环，双后端组合验收 | #213、#214、#215、#216 |

每张功能票包含相应 schema、应用能力、API、Web 交互及测试，不把测试统一推迟到最后一票。共 75 条验收条件覆盖父规格的全部 43 条用户故事；详细条件及用户故事映射在各票正文中。

必要生命周期准备先包含在 SQLite 切片中，再由 PostgreSQL 切片复用；不单独建立纯重构票或通用配置框架。注册/metrics 切片完成后，SMTP 与传输限额可以独立推进；SQLite 切片完成后，PostgreSQL 与运行策略可以独立推进。按原生阻塞关系选择已解除全部阻塞的票开始实施。

九张实施票均已关闭并在 `main` 合并；部署闭环及 #208 父规格复核记录见
[server-directories-database-first-setup-and-instance-settings-acceptance.md](server-directories-database-first-setup-and-instance-settings-acceptance.md)。
该记录区分本地可复跑的 SQLite/平台进程证据与 CI 中 PostgreSQL 14/18 矩阵证据，
不把文档发布本身视为测试通过。
