# Mock 契约域 ownership

`createHandlers(options)` 是浏览器 worker 与 Vitest node 共用的构造入口。
MSW 生命周期与 opt-in 规则遵循 ADR-0024；生产包不启用 mock。
页面、store 和 API client 不依赖内部 adapter/fixture。

| Registry 域 | Adapter | 路由与 fixture ownership |
| --- | --- | --- |
| auth | auth.ts | 登录、会话与 Setup；users fixture 提供身份，admin fixture 提供首次运行策略，Setup 与 Artifact 共享同一个 storage state |
| projects | projects.ts | Project、Member、SCM、用户目录、项目删除与项目 Secret（只存名称）；项目摘要显式组合 Pipeline 和 Build |
| pipelines | pipelineBuilds.ts | Pipeline 定义、收藏、统计，Project/Build 列表、触发、取消、重跑和删除；时间状态仍由 engine 管理 |
| agents | agents.ts | Agent、工作区与缓存；engine 用相同 Agent 能力读写槽位 |
| admin | admin.ts | User、PAT、升级包、升级指令与 Audit；升级操作使用 Agent fixture，安全动作使用 Audit 写入能力 |
| artifacts | artifacts.ts | Artifact、产物集、制品库、删除任务、S3 设置、存储一致性与 Log Archive；Build 详情、产物与日志通过 buildComposition 组合 |
| config | settings.ts | SMTP、实例安全/运行策略及产物传输设置；保存态和生效态由 admin fixture 持有 |
| overview | overview.ts | 概览；显式读取 Agent 与 fixture Build 投影并组合动态 Build |

`fixtures/*.ts` 持有各自的状态与确定性种子生成。可变集合不导出；跨域读写
使用命名能力。`*.capabilities.ts` 汇总 adapter 的窄能力，保留必要的跨域组合，
避免将 fixture 初始化互相依赖成环。共享时间、随机数与脱敏 S3 常量在 shared.ts。
构建同号合并遵循动态态优先，空动态产物列表也覆盖 fixture；日志保留原有
非空动态历史优先规则。fixture 仍按模块实例确定性初始化；Vitest 的共享
`src/test/setup.ts` 在每个用例前调用 `resetMockState`，由各域恢复自己的种子，
engine 停止旧构建并清理定时器/订阅，再经 `createHandlers` 重建
Setup、storage 和 session 闭包。`server.resetHandlers()` 本身仍只负责
MSW 路由，浏览器 demo 仍在刷新时重建。测试须自行通过 HTTP 准备前置数据，
不得依赖前一个测试的 mutation。

共享 policy 的消费者：所有受保护 adapter 使用 session guard；Project、
Pipeline/Build 与 Artifact 使用项目 admin guard；Auth 的错误响应，以及
Project、Agent、Admin、Artifact、Settings、Overview、Pipeline/Build 的
错误和校验响应统一由 policy 序列化。Admin/Artifact 使用分页解析，
Pipeline/Build 使用分页切片与稳定排序。各端点既有分页默认值、钳制/拒绝
策略及错误文案继续按其契约保留，不强行统一不同的公共语义。

新增 handler 时先按上表放入所属 adapter；使用现有 policy 和命名 fixture
能力，再经 `createHandlers` 显式注册所属域。Registry 拒绝重复 method/path；
禁止名称猜测、fallback 域、whole-db 导入及在 UI 直连 fixture。
REST 契约变更仍须同步 client 类型、API inventory 和服务端契约，不在
mock 内独自增加业务规则。

验证入口：

- `npm run test`：契约、engine、页面行为与 inventory。
- `contractPreservation.spec.ts`：固定 Date，通过真实 HTTP client 保存的
  迁移前 `caeca39` 响应快照；覆盖分页/错误、空态、状态矩阵与脱敏。
- `buildCompositionContract.spec.ts`：fixture-only、dynamic-only、同号接管、
  取消/重跑、Artifact 和 EventSource 日志的外部行为。
- `fixtureIsolationContract.spec.ts`：通过真实 client 验证用例间 fixture 隔离，
  以及相同构建 identity 重用后旧定时器、槽位和日志订阅不会泄漏。
- `npm run typecheck`、`npm run api:check`、`npm run i18n:check`、`npm run build`。
- `npm run smoke`：生产产物与懒加载验收。
- `node scripts/mock-contract-smoke.mjs`：自行启动 demo，真实 worker 的登录、
  Project/Pipeline 浏览、动态 Build 全生命周期、Artifact/Log、设置保存、
  创建用户/脱敏与 Audit。可用 `SMOKE_CHROMIUM_EXECUTABLE` 指定本机浏览器。
