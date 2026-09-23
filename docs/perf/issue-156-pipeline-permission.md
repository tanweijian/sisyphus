# Issue #156 流水线创建权限查询资源记录

测量日期：2026-09-23

命令：`cd sisyphus-web && .\node_modules\.bin\vite.cmd build`

首屏 JavaScript 按 `dist/index.html` 中的入口脚本与两个 `modulepreload`
vendor 脚本计算；文件大小使用构建产物的精确字节数。认证应用壳 chunk
单独列出。

| 构建 | 入口脚本 | Vue vendor | i18n vendor | 首屏原始总计 | 认证壳原始 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 改动前（`42c0d8e`） | 300785 B | 111536 B | 30789 B | 443110 B | 44961 B |
| 改动后（当前分支） | 300781 B | 111527 B | 30789 B | 443097 B | 43854 B |

创建权限项目列表已从全局认证壳移到流水线页面加载。非流水线页面不再请求
`GET /projects?permission=admin`，入口脚本和首屏原始总量均未超过改动前基线。
