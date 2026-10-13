# 统一流水线运行快照与轻轮询

## Problem Statement

当前用户在全局流水线页、项目交付工作台的流水线页以及旧项目详情相关流程中看到的是同一类事实：每条 Pipeline 的最近一次构建、统计摘要、运行中进度和当前任务。但这些页面各自编排同一组读取和刷新规则：先读取 Pipeline 清单，再逐条读取统计，运行中（部分场景包含失败中）再读取构建详情，并各自维护五秒轮询、页面卸载、失败保留和状态映射。

这会造成三类用户可感知的问题：首次进入页面需要等待大量逐条请求，构建数量越多越明显；多个页面的刷新时机和失败表现可能不一致；用户切换页面、筛选或返回时，旧请求仍可能回写新页面，产生闪烁或短暂错误状态。维护者也必须在多个页面同步理解同一组 Pipeline 运行语义，测试只能通过多个页面分别挂载来验证。

## Solution

建立一个有深度的 Pipeline 运行快照 module，作为全局流水线页和项目交付工作台流水线页共同使用的唯一读取 seam。module 对页面提供稳定的快照行、加载状态、过期状态、错误状态和刷新动作；API DTO 转换、请求并发、读取去重、缓存、构建详情补充、页面可见性、轮询生命周期、卸载取消、过期响应丢弃和局部失败保留都留在 module implementation 内。

首版继续使用现有 REST 契约和 MSW 契约 mock，不新增后端端点。module 对逐 Pipeline 统计读取设置有界并发，并只在需要显示运行态细节时读取构建详情；同一 scope 内的重复读取合并，静态 Pipeline 不参与轮询。后续如果真实测量证明逐条统计仍是首屏瓶颈，再以同一 seam 替换成批量读取 adapter，不改变页面 interface。

## User Stories

1. As a CI operator, I want the global Pipeline list to show its first usable rows as soon as the available data arrives, so that I can start locating a build without waiting for every row to finish loading.
2. As a project viewer, I want the project delivery workspace to show the same latest-build status and time semantics as the global Pipeline list, so that moving between pages does not require relearning the UI.
3. As a project runner, I want queued and running builds to update automatically while I am looking at the page, so that I can see scheduling and execution progress without manual refresh.
4. As a project runner, I want polling to pause when the page is hidden and resume when it becomes visible, so that background tabs do not waste requests or compete with active work.
5. As a CI operator, I want a manual refresh action to use the same snapshot rules as automatic refresh, so that a manual check cannot produce a different status interpretation.
6. As a CI operator, I want a transient refresh failure to retain the last known row and visibly mark it as stale, so that a network hiccup is not presented as “never run” or an empty Pipeline.
7. As a CI operator, I want a first-load failure to remain distinguishable from a partial row refresh failure, so that I know whether to retry the whole list or continue using known rows.
8. As a CI operator, I want completed Pipelines to stop participating in polling, so that a static page becomes quiet and predictable.
9. As a CI operator, I want a Pipeline that changes from queued to running to keep the same row identity and ordering rules, so that the list does not jump unnecessarily while I read it.
10. As a project runner, I want a newly triggered, cancelled, or rerun build to refresh its row through the same snapshot module, so that the action result appears without a full page reload.
11. As a project viewer, I want permission-limited or unavailable statistics to follow the existing “not run / unavailable” presentation rules, so that the interface does not guess authorization from an incidental request failure.
12. As a CI operator, I want filters, sorting, and query-parameter navigation to continue working while the snapshot refreshes, so that background updates do not reset my current view.
13. As a CI operator, I want switching projects or scopes to cancel or ignore requests for the previous scope, so that data from the previous project cannot appear in the new project page.
14. As a CI operator, I want duplicate consumers of the same scope to share in-flight reads, so that opening the same project workspace through a route transition does not double the network load.
15. As a CI operator, I want a slow or failed detail request for one live build to leave the rest of the Pipeline rows usable, so that one incomplete build does not block the whole page.
16. As a CI operator, I want the current task and progress displayed for running builds to use the same settled-job rules as the build detail page, so that “progress” does not imply work that has not settled.
17. As a CI operator, I want a failed build’s latest status to remain visible even if its optional detail request fails, so that a detail degradation cannot erase the primary failure fact.
18. As a project viewer, I want loading, refreshing, stale, and unavailable states to remain keyboard and screen-reader discoverable, so that background refresh does not silently change the page.
19. As a developer, I want MSW development data and Vitest contract data to exercise the same snapshot behavior, so that frontend behavior can be verified without depending on a running Server.
20. As a maintainer, I want one module to own Pipeline runtime interpretation, so that changing polling cadence, request batching, or stale-data policy has one implementation and one test surface.
21. As a maintainer, I want pages to consume a small snapshot interface instead of API DTOs and timers, so that adding another Pipeline list consumer does not replicate orchestration logic.
22. As a maintainer, I want the module to preserve the existing action semantics for run, cancel, and rerun, so that this refactor improves reads without changing user permissions or build lifecycle behavior.
23. As a maintainer, I want the module to expose stable ordering and row identity, so that tests and UI updates do not depend on response arrival order.
24. As a maintainer, I want the module to be replaceable with a batch-read adapter later, so that an efficiency improvement on the Server does not force another page rewrite.
25. As a reviewer, I want the implementation to keep the existing ADR-0024 single mock seam and existing REST contract, so that the refactor does not create a second business implementation in the frontend.

## Implementation Decisions

- Create one `Pipeline runtime snapshot` module with a narrow interface for a requested scope: global Pipeline scope or one Project scope. The interface returns immutable snapshot rows, loading/refreshing flags, last successful update time, stale row information, a first-load error, a refresh action, a targeted row refresh action, and disposal/lifecycle handling.
- Keep page-specific presentation concerns outside the module: search text, status filters, grouping, cards versus list, route query parameters, localized labels, navigation, and row action menus remain page responsibilities.
- Keep existing run/cancel/rerun write semantics and authorization rules. After a successful action, pages request a targeted snapshot refresh through the same module instead of rebuilding a row locally.
- Treat the module interface as the single external seam. The existing Pipeline and build HTTP calls become internal adapters. Do not expose API DTOs, raw HTTP errors, timer handles, or `setInterval` details to pages.
- Use a stable scope key and Pipeline key. In-flight reads for the same key are deduplicated; responses for an obsolete scope or obsolete request generation are ignored.
- Use bounded concurrency for the initial per-Pipeline statistics reads. The bound is an implementation constant that can be tuned from measurements; it must prevent an unbounded `Promise.all` fan-out while preserving the current REST contract.
- Preserve the current read model: Pipeline list, latest build reference, windowed statistics, and optional build detail for live or failed rows when the view needs progress/current-task information. A missing optional detail must not erase the latest build reference.
- Define live refresh eligibility centrally. Queued and running rows are polled; terminal rows are not. A page with no live rows stops its timer until a manual refresh or a new action makes a live row visible.
- Pause automatic refresh while the document is hidden and resume with one coalesced refresh on visibility restoration. Do not create one timer per row.
- Preserve last-known row data on a refresh error. Mark the row stale and retain an error reason for the page to render; only a failed initial list/read with no usable row data produces the page-level error state.
- Refresh failures must never convert a previously known Pipeline into a false “not run” state. A successful response with no latest build may represent “not run”; a failed response represents stale/unavailable data.
- Keep the existing five-second cadence as the initial default to avoid changing product semantics. Make cadence and concurrency internal configuration points so later measurement can tune them without changing page interfaces.
- Do not add a backend batch endpoint in this spec. If profiling shows the client still spends too long on first load, add a batch adapter behind the same module seam in a follow-up spec.
- Keep the module compatible with ADR-0024: MSW remains a network-layer contract mock, handlers remain the single source for browser demo and Vitest node tests, and the module must not become a second build lifecycle implementation.
- Prefer an implementation that can be instantiated in tests with a controlled clock and controlled HTTP responses, while the production integration owns visibility and component disposal. The public test surface remains the module interface and user-visible state transitions.
- Migrate the global Pipeline page first, then the Project delivery workspace Pipeline page. Any remaining legacy project-detail consumer must either use the same module during the migration window or be removed as part of the already accepted Project delivery workspace direction.
- Delete duplicated row loaders, live-detail derivation, polling timers, and stale-response guards only after the consuming page tests cover the migrated behavior. Do not delete behavior that is still reachable through a route or an active test without first mapping it to the workspace module.
- Preserve existing i18n keys, status colors, query-parameter behavior, responsive layout, keyboard interaction, and navigation routes.

## Testing Decisions

- Tests must assert external behavior through the runtime snapshot interface and rendered page behavior. They should not assert helper names, timer variable names, internal maps, or the order in which parallel requests happen.
- Add module-level tests for: initial loading and successful rows; bounded request scheduling; in-flight deduplication; latest-build mapping; optional detail success and failure; partial refresh failure with stale retention; first-load failure; terminal rows stopping refresh; queued-to-running transitions; hidden-page pause and visible-page coalesced refresh; scope changes ignoring obsolete responses; targeted refresh after an action; and disposal cancelling future updates.
- Use the existing MSW contract style for HTTP behavior and a controlled clock/fake timers for time-based behavior. Do not replace the network seam with per-test fetch mocks.
- Keep page tests focused on user-visible behavior: filters and sorting remain stable during refresh, stale/unavailable indicators render correctly, row actions trigger the existing API calls, and navigation/query parameters remain unchanged.
- Preserve and migrate the existing global Pipeline page tests and project workspace Pipeline tests as the prior art. Keep only the assertions that describe externally visible behavior; move repeated orchestration assertions to the runtime snapshot module tests.
- Reuse the existing pipeline statistics API contract tests to ensure the module still sends the expected query window and handles the typed response shape.
- Add one regression test proving that a slow response from the previous Project scope cannot overwrite the current scope after a route change.
- Add one regression test proving that a failed refresh does not replace a known running row with an empty or “not run” row.
- Run the frontend typecheck, full Vitest suite, i18n check, and the existing smoke path after migration. The smoke path should cover a global Pipeline page and a Project delivery workspace with a live build.

## Out of Scope

- No new REST endpoint, database schema, Server scheduler behavior, or Agent behavior.
- No change to Pipeline, Build, Job, Stage, Artifact, Log, Role, or authorization semantics.
- No redesign of the global Pipeline page or Project delivery workspace information architecture.
- No change to the five-second default cadence in this spec.
- No replacement of MSW with another mock framework and no use of mock code as a second business implementation.
- No rewrite of Build detail polling or BuildLogView SSE handling; those remain separate modules with their existing interfaces.
- No client-side synthesis of project-wide build pagination or new aggregate health score.
- No removal of the legacy ProjectDetailView solely because this module is introduced; its removal follows the accepted Project delivery workspace migration and must be verified separately.
- No speculative caching across browser sessions or persistence in localStorage.

## Further Notes

- The module is a read model for current Pipeline runtime presentation. It does not replace the Build Snapshot domain concept, which remains the historical definition of what a Build executed.
- The primary efficiency win in the first increment comes from request deduplication, bounded concurrency, avoiding unnecessary live-detail reads, stopping idle polling, and pausing hidden pages. A future batch adapter can provide a larger win without changing page callers.
- The implementation should record enough timing information in development or tests to compare first usable row time, total initial load time, request count, and refresh request count before and after migration. These measurements are acceptance evidence, not new product telemetry.
- The recommended delivery order is: define the module interface and tests; migrate the global Pipeline page; migrate the Project workspace Pipeline page; migrate or remove any remaining legacy consumer; then delete duplicated orchestration and run the full frontend checks.
