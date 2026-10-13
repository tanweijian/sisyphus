# sisyphus-web

sisyphus 的 Web 前端工程（ADR-0003：Vue 3 + TypeScript + Vite；ADR-0020：
12 页 IA + 混合式编辑器）。构建产物输出到 `dist/`——sisyphus-server 经
rust-embed 内嵌该目录产物对外提供静态服务与 SPA fallback（release 编译期
嵌入、debug 运行时读盘，ADR-0005），server 侧零改动。

本地覆盖目录（同名文件压过内嵌资源）在 Server 数据目录的 `web/` 子目录。

首次在本目录执行 `npm ci` 后，`cargo run -p sisyphus-server` 会自动运行
`npm run build`；前端源码或构建配置变化会触发重新构建。使用独立 Vite
开发服务或预构建 dist 时，可设置 `SISYPHUS_SKIP_WEB_BUILD=1` 跳过。

## 目录约定

- `src/api/`：单实例 API 客户端——`http.ts`（fetch 核心：cookie 会话 + 可选
  Bearer PAT 双通道、401 统一落登录、统一错误形态 `code`/`message`/`detail`
  按 code 分支、校验清单 `detail.errors` 按字段路径定位）+ `http-singleton.ts`
  （模块级单实例）+ `client.ts`（端点级封装：auth/setup）+ `types.ts`
  （错误形态类型）。
- `src/model/`：`sisyphus-codegen` 生成的 Pipeline 类型、规则码与对账样本，
  加上手写的编辑器辅助和实时校验；Rust serde 样本的类型断言由 `typecheck` 检查。
- `src/i18n/`：zh 源语言 + en 全量对译 catalog（`locales/`）+ 装配
  （`index.ts`）。key 集合一致性由 `npm run i18n:check` 强制（CI 挂）。
- `src/stores/`：Pinia store（auth 等）。
- `src/composables/pipelineRuntimeSnapshot.ts`：流水线运行快照公开读取缝。
  `createPipelineRuntimeSnapshot(scope)` 接收全局或项目 scope（支持响应式切换），
  返回只读 `state`、全量 `refresh`、单行 `refreshRow` 和幂等 `dispose`；
  在 Vue effect scope 内自动释放。相同 scope 共用在途读取和缓存，最后一个
  消费者释放时取消请求并清理。模块分别限制统计与详情各最多四路读取，
  慢详情不阻塞其它行的统计或轮询；同一构建的已知详情保留到新详情读取成功。
  项目 scope 仅提供摘要，全局 scope 按需补充运行/失败详情。模块负责数据映射、
  五秒活跃行刷新、可见性暂停、失败保留与过期标记，页面保留展示及写动作。
  全局 `PipelinesView` 与项目 `ProjectWorkspacePipelines` 是运行行的消费者；
  旧 `ProjectDetailView` 已按 ADR-0028 移除。概览最近构建和构建页分页读取
  是独立的构建列表契约，不派生 Pipeline 运行行。
- `src/views/`：12 页 IA + 登录 + 初始化引导（页面实现归各页面票）。
- `src/components/`：页面组件（侧栏、轨道、表单、日志流等，页面票落地）。
- `src/router/`：路由表（ADR-0020 12 页 IA）+ 守卫（会话恢复 `/auth/me`
  锚点、未认证重定向登录 + 回跳、`/setup` 引导位）。
- `src/mocks/`：MSW 契约 mock 底座（ADR-0024，票 #101）——`db.ts`（确定性
  fixture：真实规模项目/流水线/构建/Agent + 空态/错误态钩子）、`engine.ts`
  （动态构建生命周期：触发/重跑排队 → 运行 → 步骤/输出推送 → 终态）、
  `handlers.ts`（核心链路 REST handlers，dev worker 与 vitest node 共用）、
  `eventSource.ts`（SSE 日志流替身——MSW 拦不到 EventSource）。真实后端就绪
  后，handler 仍为无后端 demo 与隔离组件测试保留；`npm run dev` 默认关闭
  MSW 并走真实 server，`npm run demo` 才显式打开。两边 method/path 由
  `apiInventory.ts` 与 `npm run api:check` 对账，demo 退役后再收敛 handler。

## 依赖纪律

依赖锁版本（`package-lock.json` 提交，CI `npm ci` 按锁文件安装）。
**不引入 Vue Flow**（ADR-0020：编辑器不是画布；无消费者则不装）。

## 脚本

- `npm run dev`：Vite dev server（`/api` 代理到本机 server 默认 8080 端口，
  开发期前后端同源，cookie 会话与 CSRF 语义一致）。
- `npm run demo`：演示模式（ADR-0024，票 #101）——经 `.env.demo` 打开
  `VITE_ENABLE_MOCK`，挂载 MSW worker + SSE 日志流替身，全应用在 mock
  数据上可用且无需本机后端（登录页任意非空账号密码即可进入；空凭据可
  演示登录失败路径）。关闭开关的 `npm run dev` 走 proxy 连真后端，行为
  与现状一致。handler/fixture 代码经动态 import + `import.meta.env.DEV`
  守卫不进生产产物；`public/mockServiceWorker.js` 会被原样复制进 `dist/`，
  但生产无 `setupWorker` 注册，纯惰性文件无行为。
- `npm run build`：vue-tsc 类型 + vite 构建，产物进 `dist/`。构建阶段预编译
  zh/en catalog，并通过 Rollup 模块元数据守卫 Vue I18n 生产包只保留
  runtime-only 能力；消息编译器导出重新进入 bundle 时构建直接失败。
- `npm run preview`：预览构建产物。
- `npm run api:check`：对账 Axum router、OpenAPI snapshot 与 MSW handler，
  逐条报告新增/缺失的 method/path；也会由全量 vitest 自动执行。
- `npm run typecheck` / `npm test` / `npm run i18n:check`：CI 三件套
  （vue-tsc 类型 + vitest 行为/接口清单测试 + i18n 对账）。
- `npm run smoke`：headless 冒烟（票 B4-T9）——`vite preview` 伺服 `dist/`，
  playwright 在真实浏览器里走通 12 页主路径 + i18n 切换 + 登录/引导公开页。
  后端经 playwright `page.route` 拦截 `/api/v1/**` 注入 mock（不拉真后端）；
  数据往返由 Rust `web_handshake.rs` 进程内 oneshot 兜底。本地跳过 chromium
  下载可用 `SMOKE_CHROMIUM_EXECUTABLE` 指向系统 Chrome/Edge。CI 在 `build`
  后 `npx playwright install --with-deps chromium` 再跑（见 `.github/workflows/ci.yml`）。
- `node scripts/pipeline-runtime-benchmark.mjs BEFORE_URL AFTER_URL OUTPUT_JSON`：
  对两套生产预览测首个可用行、初载请求与五分钟轮询；沿用 smoke 的构建产物
  拦截缝，浏览器时钟加速，不加入产品遥测。复跑与实测结果见
  [运行快照验收记录](../docs/specs/pipeline-runtime-snapshot-acceptance.md)。

### i18n chunk 体积基线

票 #155 于 2026-09-23 使用同一 Node/Vite 环境执行 `npm run build`，并以
Node `zlib.gzipSync` 统计 `dist/assets/i18n-vendor-*.js`：

| 构建 | 原始大小 | gzip 大小 |
| --- | ---: | ---: |
| 消息运行时编译 | 56,032 bytes | 18,838 bytes |
| 消息预编译 + runtime-only | 30,789 bytes | 11,538 bytes |
| 减少 | 25,243 bytes（45.05%） | 7,300 bytes（38.75%） |

## 测试纪律

Vitest + Vue Test Utils，只测外部行为（用户可见状态、DOM 事件、网络请求/
响应形态断言），不测组件内部结构。组件挂载测试的驱动缝按 ADR-0024 收敛：
经真实 http client 打 MSW node handlers（`src/mocks/node.ts`，fixture 即
测试数据），新 spec 优先走该缝，逐票淘汰手写 fetch mock。
质量门工具的诊断文本是维护者直接消费的命令接口，可以断言具体差异输出。
headless 冒烟补 jsdom 测不到的构建/路由/历史 API 面（真实浏览器驱动）。
