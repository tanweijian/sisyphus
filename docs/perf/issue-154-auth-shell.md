# Issue #154 首屏资源记录

测量日期：2026-09-23

命令：`cd sisyphus-web && npm run build`

首屏 JavaScript 按 `dist/index.html` 中的入口脚本与两个 `modulepreload` vendor
脚本计算；gzip 使用 Node.js `zlib.gzipSync`。认证应用壳 chunk 单独列出。

| 构建 | 首屏原始 | 首屏 gzip | 认证壳原始 | 认证壳 gzip |
| --- | ---: | ---: | ---: | ---: |
| 改动前（`aba39a4`） | 588.93 kB | 188.62 kB | 与入口同步 | 与入口同步 |
| 改动后（`codex/issue-154-async-auth-shell`） | 420.38 kB | 139.92 kB | 44.96 kB | 13.06 kB |

改后构建输出没有新的 500 kB chunk warning。
