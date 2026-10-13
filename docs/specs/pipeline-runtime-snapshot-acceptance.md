# Pipeline 运行快照迁移验收（#221）

2026-10-13 完成，关联父票 #218、前置迁移 #219 / #220 与
[运行快照规格](pipeline-runtime-snapshot.md)。本票开发基点为 `99631f8`，
性能迁移前基线为 `f7e756a`（#219 引入共享 module 之前），测量后的版本为
`0f84459`；评审后的补丁恢复设置页删除反馈并改进测试驱动。

## 消费者与清理

- 全局 `PipelinesView` 与项目 `ProjectWorkspacePipelines` 仅消费
  `createPipelineRuntimeSnapshot`，不包含 row loader、stats/detail 派生、
  Pipeline 轮询 timer 或 stale-response guard。
- 生产路由的四个项目入口均加载 `ProjectWorkspaceView`。旧
  `ProjectDetailView` 仅被旧详情测试与创建流程测试引用；创建流程迁移到
  真实工作台后，删除旧组件及旧测试，移除其第二套项目运行编排。
- `ProjectWorkspaceBuilds` 的 Pipeline 清单仅用于筛选选项；概览的轮询
  读取项目最近构建分页，不读取 Pipeline stats，也不派生运行行。
  Build detail / 日志的既有轮询与 SSE 保持其独立读取边界。
- 补齐原有测试覆盖时修复工作台的兼容缺口：新建弹窗使用 push 保留
  浏览器来源历史；成员保存后通知工作台回读 effective_role，避免自降权限
  后继续显示管理入口。两处均先运行失败用例，再修复并验证通过。评审补齐
  删除响应中的清理任务 query 与冻结提示；新增成员测试通过真实 DOM 键盘操作驱动。

复核搜索（仓库根执行）：

```powershell
rg -n 'ProjectDetailView' sisyphus-web/src
rg -n 'loadRow|liveBuildInfoFor|refreshLiveRows|pipelinesApi.stats|setInterval|generation|requestId' sisyphus-web/src/views/PipelinesView.vue sisyphus-web/src/views/ProjectWorkspacePipelines.vue
rg -n 'pipelinesApi.stats' sisyphus-web/src -g '!*.spec.ts'
```

前两条无匹配；第三条仅命中 `composables/pipelineRuntimeSnapshot.ts`。

## 删除旧测试前的行为覆盖映射

| 旧详情测试覆盖的用户行为 | 保留 / 迁移后的验收 |
| --- | --- |
| 首载骨架、项目标题、仓库信息、有效角色、404、读取失败重试 | `ProjectWorkspaceView.spec.ts`；404 回退入口新增回归；`PipelineCreationFlow.spec.ts` 的角色失败重试 |
| viewer / runner / admin 的读写入口、创建权限独立于成员接口 | `ProjectWorkspaceSettings.spec.ts`、`ProjectWorkspaceView.spec.ts`、迁移后的 `PipelineCreationFlow.spec.ts` |
| 流水线项目隔离、行导航、状态排序、清单错误重试及空态 | `ProjectWorkspacePipelines.spec.ts`、`ProjectWorkspaceView.spec.ts`、`pipelineRuntimeSnapshot.spec.ts` |
| 原长页行内运行 / 取消 / 失败重跑 | 长页随 ADR-0028 工作台迁移退役；当前项目分区已由既有测试明确为只读。现存全局页动作由 `PipelinesView.spec.ts` 验证 API、权限与 toast，module 验证动作后的 targeted refresh |
| 多 Pipeline 最近构建、空态、行进入详情、刷新保留列表 | 工作台使用服务端项目分页；`ProjectWorkspaceView.spec.ts` 新增 live 刷新保留、失败重试、行导航回归；`ProjectWorkspaceBuilds.spec.ts` 验证全量排序与分页 |
| 成员添加 / 移除 / 整组保存 | `ProjectWorkspaceSettings.spec.ts` 新增添加、移除及保存响应回显回归 |
| 成员自降权限后隐藏写入口 | `ProjectWorkspaceView.spec.ts` 新增设置保存后回读有效角色回归 |
| SCM 凭据保存 / 清除、不回读密码、测试连接展示 head | `ProjectWorkspaceSettings.spec.ts` 新增完整凭据流程回归 |
| 编辑仓库与默认分支后更新元数据 | `ProjectWorkspaceSettings.spec.ts` 的基本信息保存与成功提示；保存事件仍由工作台回读项目 |
| 全局管理员删除、取消确认、不允许删除时显示原因 | `ProjectWorkspaceSettings.spec.ts` 新增取消确认、成功返回项目库并携带 deletion 任务号与冻结提示、409 保留错误回归；`ProjectsDeletionDemo.spec.ts` 验证项目库清理卡片 |
| 锁定项目创建、真实来源、首存 / 续存 / 浏览器返回 | `PipelineCreationFlow.spec.ts` 迁到工作台真实路由，保留来源查询、无写草稿与首存条件请求 |
| 创建弹窗取消、关闭、Escape、浏览器返回及焦点恢复 | `PipelineCreationFlow.spec.ts` 新增四种工作台关闭方式回归 |

组件 / module 测试继续使用真实 API client + MSW 共享 handlers，未新增 fetch
mock 或产品业务 mock。性能脚本仅复用 ADR-0024 已明确保留的构建产物 smoke
拦截缝及静态 fixture，不模拟新的构建生命周期。

## 性能实测

Windows、Node 24.21.0、Vite 6.4.3、Playwright 1.62.1、Edge
155.0.4283.45；两套生产构建在独立 preview 端口，1440×900、中文、全新浏览器
context。20 条同项目 Pipeline，静态场景全部成功；live 场景一条运行中、
一条排队中、其余成功。初载每个运行读取响应延迟 100ms，`p03` 的 stats
延迟 1200ms，制造可重复的尾部慢响应。单次样本，非统计显著性结论。

时间从页面导航起算，包含认证、chunk 加载及渲染。首个可用行以真实 DOM
出现状态与构建号为准；初载完成需全部预期读取结束且加载 / 刷新指示消失。
请求数只计 `/api/v1/**`；括号内为 inventory / stats / optional detail
运行读取请求，不含认证、收藏及项目元数据。初载完成后安装前已捕获的浏览器
时钟暂停，推进 60 个五秒 tick，并等待每轮真实 HTTP 与页面 Promise 落定，
得到五分钟**逻辑时间**的计数，未实际等待五分钟。页面保持可见、状态固定；
不将该结果外推为真实 Server 的吞吐或生产耗时。

| 页面与场景 | 首个可用行 ms（前 → 后） | 初载完成 ms（前 → 后） | 初载 API 请求（前 → 后） | 五分钟轮询请求（前 → 后） |
| --- | ---: | ---: | ---: | ---: |
| 全局静态 | 1526 → 394 | 1555 → 1501 | 24 (21) → 24 (21) | 0 → 0 |
| 全局 live | 1521 → 394 | 1546 → 1468 | 25 (22) → 25 (22) | 180 → 180 |
| 项目静态 | 1501 → 384 | 1509 → 1507 | 23 (21) → 23 (21) | 0 → 0 |
| 项目 live | 1513 → 385 | 1520 → 1506 | 23 (21) → 24 (22) | 1260 → 180 |

项目 live 轮询减少 85.7%：旧实现每轮重读清单及全部 20 条 stats；新实现
仅两条 live stats + 一条 running detail，共 3 次。全局旧实现本来就只刷新
live 行，本场景请求数不减少。项目初载增加的一次读取是共享 module 补充的
running detail。首个可用行不再等待最慢行；初载请求数量与总时间没有明显
改善，仍受逐行 REST 契约限制。没有添加后端批量端点或产品遥测。

原始记录含逐端点轮询次数：
[pipeline-runtime-snapshot-performance-20261013.json](pipeline-runtime-snapshot-performance-20261013.json)。

## 复跑

使用已有 `sisyphus-web/node_modules`，工作文件全部在仓库内。仓库根准备
迁移前源码；以下 PowerShell 路径以当前仓库为准：

```powershell
New-Item -ItemType Directory -Force .scratch/221 | Out-Null
$env:TEMP = (Resolve-Path .scratch/221).Path
$env:TMP = $env:TEMP
git archive f7e756a sisyphus-web -o .scratch/221/before.tar
tar -xf .scratch/221/before.tar -C .scratch/221
New-Item -ItemType Junction -Path .scratch/221/sisyphus-web/node_modules -Target (Resolve-Path sisyphus-web/node_modules).Path
```

分别在 `.scratch/221/sisyphus-web` 与 `sisyphus-web` 运行
`node node_modules/vite/bin/vite.js build`，然后在两个终端中分别运行：

```text
node node_modules/vite/bin/vite.js preview --port 4174 --strictPort --host 127.0.0.1
node node_modules/vite/bin/vite.js preview --port 4175 --strictPort --host 127.0.0.1
```

在 `sisyphus-web` 执行；本机使用 `SMOKE_CHROMIUM_EXECUTABLE` 指定 Edge，
也可使用已安装的 Playwright Chromium：

```text
node scripts/pipeline-runtime-benchmark.mjs http://127.0.0.1:4174 http://127.0.0.1:4175 ../.scratch/221/performance.json
```

## 完整验证

- typecheck：`vue-tsc -b --noEmit` 通过。
- 完整 Vitest：66 个文件、530 项测试通过（包含 API inventory 契约检查）。
- i18n check：zh-CN / en-US 1044 keys 一致。
- 生产构建通过；现有 smoke 36 项断言通过，包含全局 running 状态与当前任务、
  项目 live Pipeline、四个工作台路由、筛选、浏览器历史及语言切换。

本机 npm 启动器指向缺失的全局 npm 安装，因此直接用 Node 调用了 package
scripts 对应的本地 vue-tsc / Vitest / Vite 与检查脚本；未更改依赖锁或检查范围。

## 父票 #218 验收复核

2026-10-13 认领父票时，#219、#220、#221 均已关闭，实现已在当前分支。
以 `f7e756a` 为迁移基点完成 Standards / Spec 两轴评审，并补齐四处缺口：

- 统计与可选详情分别限制最多四路并发，避免慢详情占住统计读取槽。
  MSW 回归在前四条运行中详情持续等待时，验证清单后续静态行仍可使用。
- 同一最新构建的详情刷新期间保留进度、当前任务、耗时与既有 stale/error；
  详情成功才清除退化状态，避免每次轮询短暂显示空值。
- 可选详情不再阻止其它活跃行的五秒刷新。受控时钟回归验证一行详情持续
  等待时，另一行仍在两个 tick 内经历 queued → running → succeeded。
  同一行仍合并在途读取，隐藏、终态和释放后的停止规则保持不变。
- 项目摘要 scope 不读取未展示的可选详情；项目过期行用自己的最后成功
  读取时间显示「上次成功更新」，沿用现有双语键和语义化 time 元素。

新增用例通过规格预先指定的 module interface 与渲染页面边界验证；先复现
失败再修复，继续使用 MSW 和受控时钟。修复后两轴复核均为 0 项遗留发现。
最终 typecheck、66 文件 / 534 项 Vitest、1044 keys i18n check、生产构建和
36 项浏览器 smoke 全部通过。已有的全局 live / 项目 live 冒烟路径保持通过。

使用上文相同的场景与浏览器环境，对 `f7e756a` 与父票验收补丁重新测量。
下表为最终补丁的单次样本，上面的 #221 表格保留为原始迁移记录；请求范围、
模拟延迟及五分钟逻辑时间的口径相同，不代表真实 Server 的生产性能。

| 页面与场景 | 首个可用行 ms（前 → 后） | 初载完成 ms（前 → 后） | 初载 API 请求（前 → 后） | 五分钟轮询请求（前 → 后） |
| --- | ---: | ---: | ---: | ---: |
| 全局静态 | 1462 → 339 | 1480 → 1446 | 24 (21) → 24 (21) | 0 → 0 |
| 全局 live | 1460 → 356 | 1479 → 1432 | 25 (22) → 25 (22) | 180 → 180 |
| 项目静态 | 1454 → 355 | 1460 → 1473 | 23 (21) → 23 (21) | 0 → 0 |
| 项目 live | 1453 → 355 | 1459 → 1466 | 23 (21) → 23 (21) | 1260 → 120 |

项目 live 的每轮请求为两条 stats，不再补充摘要页未展示的 detail，五分钟
轮询请求减少 90.5%。静态页均保持零轮询；初载请求数与总耗时仍受逐行 REST
契约限制。脚本按实际使用详情的全局 scope 判断初载请求下限，避免项目摘要
减少一次请求后错误地等待下一轮轮询才记录初载完成。

原始记录：[父票验收性能数据](pipeline-runtime-snapshot-parent-verification-20261013.json)。
复跑可沿用上文命令，将工作目录与输出路径改为 `.scratch/218`；前置基线
仍为 `f7e756a`，后置构建使用本记录所在提交。
