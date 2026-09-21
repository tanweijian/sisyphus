# 项目详情交付工作台验收记录

本记录对应 GitHub issue #153，覆盖 [项目详情交付工作台规格](project-detail-delivery-workspace.md) 的最终发布验收。验收基线为当前 `main`，浏览器范围为桌面与 768px 平板；语言覆盖 `zh-CN`/`en-US`，主题覆盖浅色/深色。

## 证据矩阵

| 验收面 | 自动化证据 |
| --- | --- |
| 旧详情 URL、四个子路由、深链、查询参数及前进/后退 | `src/router/__tests__/projects.spec.ts`、`src/views/__tests__/ProjectWorkspaceView.spec.ts`、`scripts/smoke.mjs` 的 `project workspace routes + browser history` |
| viewer/runner/项目 admin/全局 admin 的页面显隐 | `ProjectWorkspaceView.spec.ts`、`ProjectWorkspaceSettings.spec.ts` |
| 服务端越权拒绝与有效角色契约 | `sisyphus-server/tests/authorization.rs`、`sisyphus-server/tests/builds_rest.rs`、`src/mocks/__tests__/projectsContract.spec.ts` |
| 摘要口径、Pipeline 排序/筛选/运行/停止/重跑及参数失败保留 | `ProjectWorkspaceView.spec.ts` |
| 项目级构建聚合、服务端分页、稳定排序、陈旧/错误/空态 | `ProjectWorkspaceBuilds.spec.ts`、`sisyphus-server/tests/builds_rest.rs` |
| 设置分区独立加载/保存、凭据不回读、权限错误重试 | `ProjectWorkspaceSettings.spec.ts` |
| 桌面构建产物路由与关键路径 smoke | `scripts/smoke.mjs`；覆盖概览、流水线、构建、设置和浏览器历史 |
| 中英文、深浅主题、768px 响应式与截图检查 | `src/views/__tests__/PipelineEditorView.spec.ts` 的双语回归、`src/App.spec.ts`/`useBreakpoint.spec.ts`、`scripts/screenshots.mjs` |

## 本地复跑

```text
npm run typecheck
npm run test
npm run i18n:check
npm run build
npm run smoke
```

`npm run smoke` 使用构建产物和真实浏览器，拦截 API 注入可重复 fixture；它同时验证工作台四个子路由的懒加载、项目级构建聚合返回形状、筛选查询参数以及浏览器返回后的路由恢复。页面级 Vitest 负责细粒度状态与权限矩阵，Rust REST 测试负责服务端授权边界，两者不以“前端隐藏按钮”替代彼此。
