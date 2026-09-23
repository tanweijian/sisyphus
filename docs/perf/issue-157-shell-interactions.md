# Issue #157 应用壳交互资源记录

测量日期：2026-09-23

命令：

```powershell
cd sisyphus-web
.\node_modules\.bin\vite.cmd build --manifest
node scripts/smoke.mjs
```

## 测量口径

认证首屏取管理员首次进入 `/`、工作台标题可见时浏览器已经请求的 JavaScript。
原始大小使用构建产物字节数；gzip 使用 Node.js `zlib.gzipSync`。请求数量只计
JavaScript，最大 chunk 取 `dist/assets/*.js` 中最大文件。改动前 gzip 总量按
Vite 构建输出的逐文件 gzip 值汇总，因此保留两位小数。

| 构建 | 认证首屏原始 | 认证首屏 gzip | JS 请求 | 最大 chunk |
| --- | ---: | ---: | ---: | ---: |
| 改动前（`61980ab`） | 643.50 kB | 200.63 kB | 25 | 300.78 kB |
| 改动后（当前分支） | 515.33 kB | 159.75 kB | 16 | 300.90 kB |
| 差值 | -128.17 kB | -40.88 kB | -9 | +0.12 kB |

改动后构建无 500 kB chunk warning。入口 chunk 增加 117 B，但认证首屏的总体
原始体积、gzip 体积和请求数均下降。

## 延迟加载边界

| 交互单元 | 改动前 | 改动后 | 结论 |
| --- | --- | --- | --- |
| 桌面用户菜单 | `AppShell` 首屏同步加载 `NDropdown`、菜单图标和偏好逻辑 | 首次点击用户卡时加载 `UserMenu`；`AppShell` 从 43.85 kB / 12.72 kB gzip 降到 18.94 kB / 6.04 kB gzip | 保留拆分，直接减少首屏资源 |
| 移动端抽屉 | 桌面和窄屏均同步加载 `NDrawer`、滚动与弹层依赖 | 窄屏首次点击汉堡时加载 `MobileNavDrawer`（20.87 kB JS + 0.87 kB CSS） | 保留拆分，桌面不再为移动交互付费 |
| 语言、主题、退出 | 与用户菜单一起同步加载 | 作为 `UserMenu` 的同一交互单元加载 | 不继续拆成多个微型 chunk，避免增加请求而没有额外首屏收益 |

加载期间保留原用户卡或汉堡按钮，不移除侧栏、顶栏和页面内容；动态导入失败会
复位打开状态并允许下次点击重试。headless smoke 验证桌面首屏不请求两个可选
交互块，首次点击后才请求对应 chunk，并覆盖桌面语言切换、窄屏导航、主题切换
和退出。
