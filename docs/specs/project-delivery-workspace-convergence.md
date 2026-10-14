# 项目交付工作台收敛与旧项目详情删除

> 状态：已实现。对应实现 ticket 为 #221，验收记录见 `pipeline-runtime-snapshot-acceptance.md`。

## Problem Statement

项目详情曾经同时存在两套实现。一套是 ADR-0028 规定的项目交付工作台，以概览、流水线、构建、设置四个分区承载项目运行与管理；另一套是旧的长页面项目详情，自己编排项目元数据、Pipeline 清单、最近构建、成员、SCM 凭据、危险操作和 Pipeline 创建。

正式路由已经指向项目交付工作台，但旧项目详情仍被测试和创建流程引用。维护者需要在两套 interface 之间判断哪一套行为才是当前契约，项目权限、创建流程、错误保留和删除反馈容易发生漂移。旧实现还保留一套独立的 Pipeline 运行编排，与共享运行快照 module 的 seam 不一致。

用户看到的风险是同一个项目入口在不同导航来源下可能呈现不同信息架构或动作语义；维护者看到的风险是修改一次项目行为要同步两套 implementation 和两套测试。

## Solution

让项目交付工作台成为项目详情的唯一产品 seam。所有项目详情入口继续进入同一个工作台，工作台负责读取项目基本信息、识别当前分区、处理分区刷新和管理创建弹窗；概览、流水线、构建、设置各自负责本分区的用户行为。删除旧长页面及只服务旧页面的测试和创建流程引用，把仍有价值的用户行为迁移到工作台和分区的外部行为测试中。

工作台保留 ADR-0028 的四分区信息架构、既有路由、角色语义、局部失败策略和 Naive UI 视觉体系。删除旧实现不引入新的后端契约，不改变项目、Pipeline、Build、成员或 SCM 凭据的领域语义。

## User Stories

1. As a project viewer, I want every project link to open the same delivery workspace, so that the project entry has one predictable information architecture.
2. As a project viewer, I want the legacy project URL to remain the overview entry, so that existing bookmarks continue to work.
3. As a project viewer, I want to switch between overview, pipelines, builds, and settings through stable sub-routes, so that each concern has a direct and shareable location.
4. As a project viewer, I want the workspace header to show the project name, SCM type, and repository link, so that I can confirm which project I am operating on.
5. As a project viewer, I want a missing or inaccessible project to show the established not-found state, so that private projects are not partially disclosed.
6. As a project viewer, I want a project load error to offer retry without replacing it with an empty project state, so that transient failures remain distinguishable.
7. As a project viewer, I want Pipeline rows to be isolated to the current project, so that another project’s Pipeline cannot appear in the workspace.
8. As a project viewer, I want Pipeline name search and status filters to survive refresh and browser navigation, so that I can share and revisit the same view.
9. As a project viewer, I want switching projects to clear filters that belong to the previous project, so that stale query state does not hide the new project’s rows.
10. As a project runner, I want to enter a Pipeline’s build list from its row, so that the workspace keeps execution details one navigation away.
11. As a project viewer, I want the builds section to use the project-level chronological feed, so that builds across Pipelines remain correctly sorted and paginated.
12. As a project viewer, I want recent builds and live status to retain known data during a partial refresh failure, so that a transient error is not presented as an empty project.
13. As a project admin, I want the new Pipeline action to appear only when my effective project role permits it, so that the interface does not advertise unavailable mutations.
14. As a project admin, I want Pipeline creation to preserve the locked project, conditional create semantics, and browser return source, so that cancelling or returning does not lose my context.
15. As a project admin, I want closing the creation flow through cancel, close, Escape, or browser back to restore focus to the launch control, so that keyboard navigation remains coherent.
16. As a project admin, I want project settings to separate basic information, members, SCM credentials, and dangerous actions, so that high-impact operations are easy to understand and confirm.
17. As a project viewer or runner, I want sensitive settings sections hidden when my role cannot manage them, so that read-only access does not appear as broken disabled controls.
18. As a project admin, I want member changes to refresh the effective role shown by the workspace, so that losing management access immediately hides management actions.
19. As a project admin, I want SCM credentials to remain write-only and testable without exposing stored secrets, so that moving the page does not weaken credential handling.
20. As a global admin, I want project deletion to require explicit confirmation and preserve the deletion task feedback, so that a dangerous action is visible and recoverable.
21. As a user, I want project metadata edits to update the shared workspace header after success, so that the page does not show stale repository information.
22. As a maintainer, I want one project-detail implementation, so that a project behavior change has one implementation and one locality of knowledge.
23. As a maintainer, I want tests to cross the project delivery workspace seam, so that tests describe user-visible behavior rather than the deleted long-page implementation.
24. As a maintainer, I want the workspace to compose the existing Pipeline runtime snapshot module, so that project Pipeline status has one read model across global and project pages.
25. As a reviewer, I want the removal to preserve ADR-0028 and ADR-0024 constraints, so that cleanup does not become an information-architecture rewrite or a second mock business implementation.

## Implementation Decisions

- Use the project delivery workspace as the single external project-detail seam. The workspace selects the active section from the named route and passes the loaded project plus refresh coordination to the section implementation.
- Keep the four routes stable: overview at the project root, Pipeline list, project build feed, and settings. Keep the existing single-Pipeline editor and build-detail routes unchanged.
- Treat project loading as a workspace concern. A project read failure has three user-visible outcomes: initial loading, not-found, or retryable error. A successful project read is the prerequisite for rendering section content.
- Guard project reads with a request generation or equivalent scope identity. A late response from a previous project must not replace the current project or remount an obsolete section.
- Preserve the workspace refresh action and allow it to refresh the project shell plus the active section without destroying known section data unnecessarily.
- Keep section interfaces narrow: sections receive the current project and refresh coordination; they do not reimplement route-level project loading, role inference, or workspace navigation.
- Keep the Pipeline section on the shared Pipeline runtime snapshot module. The workspace provides the project scope; the section owns search, status filters, sorting, route query parameters, row navigation, and rendering.
- Keep the Builds section on the project-level build aggregation contract. Do not rebuild project pagination by fetching every Pipeline and merging client-side.
- Keep Overview focused on project delivery facts and recent builds. Do not introduce a synthetic project health score or duplicate Pipeline runtime orchestration there.
- Keep Settings divided into basic information, access control, SCM credentials, and dangerous operations. Independent saves retain independent error and success states; there is no cross-section “save all”.
- Use the server-provided effective project role to decide which actions and settings sections are visible. Do not infer permissions by intentionally provoking 403 responses.
- Preserve the creation flow’s locked project, conditional create request, no-overwrite-on-conflict behavior, source query, close semantics, and focus restoration.
- Preserve deletion confirmation, server deletion task feedback, and project-library return behavior. A successful deletion must not leave the deleted project mounted as a normal workspace.
- Delete the old long-page project detail implementation and its dedicated tests only after mapping each still-valid behavior to a workspace, section, creation-flow, or project-library test.
- Remove imports and test fixtures that exist only for the deleted implementation. Keep route names and links that are still part of the supported project detail navigation.
- Keep ADR-0024’s MSW network-layer seam. Component and workspace tests use the real HTTP client against shared handlers; no per-test fetch mock or replacement business implementation is introduced.
- Record the deletion and migration as a cleanup under ADR-0028. This spec does not add a new domain glossary term or alter existing ADR decisions.

## Testing Decisions

- Tests assert user-visible workspace behavior through the route-level seam: loading, not-found, retry, section navigation, query restoration, role-gated actions, settings visibility, creation-flow closure, deletion feedback, and project switching.
- The highest-value tests mount the workspace with a real router and MSW-backed HTTP client. They should not import the deleted long-page component or assert internal section selection helpers.
- Keep focused section tests for Pipeline filtering and runtime snapshot rendering, project build pagination, and settings mutations. These tests verify the section interface and its user-visible states.
- Preserve test coverage for all behaviors mapped from the old implementation: project header and errors, role-dependent actions, Pipeline isolation and navigation, recent builds, member management, SCM credential handling, project edits, deletion confirmation and feedback, and Pipeline creation.
- Add a regression test that a late project response cannot remount the old project’s section after switching projects.
- Add a regression test that saving membership and losing admin role causes the workspace to reread effective role and hide management controls.
- Add keyboard-driven tests for Pipeline creation cancellation, close, Escape, browser back, and focus restoration.
- Add deletion feedback tests covering confirmation cancellation, successful asynchronous deletion, frozen project state, and backend conflict/error messaging.
- Keep MSW handlers and fixture data as the single contract mock seam. Tests should assert request and rendered behavior, not mock database internals.
- Full acceptance consists of frontend typecheck, complete Vitest, i18n catalog check, production build, and browser smoke covering all four workspace routes, creation, filtering, language switching, live Pipeline state, and project deletion feedback.

## Out of Scope

- No new Project, Pipeline, Build, Job, Artifact, Log, Role, or SCM domain concept.
- No redesign of the project delivery workspace information architecture; ADR-0028 remains the source of truth.
- No new backend endpoint or schema change beyond contracts already accepted by ADR-0028 and the existing project workspace implementation.
- No change to project-level authorization rules or server-side enforcement.
- No change to the global Pipeline page, Build detail page, or BuildLogView SSE behavior except their existing navigation into the workspace.
- No replacement of MSW or creation of a second mock business implementation.
- No deletion of supported route names, deep links, browser history behavior, or query parameters.
- No speculative project health score, cross-section transaction, or “save all” workflow.

## Further Notes

- This work is already implemented and verified in #221. The old component and its dedicated test were removed after behavior coverage was mapped to workspace and section tests.
- The deletion test is positive here: removing the old module concentrates project-detail complexity in the ADR-0028 workspace and removes a second project-detail seam; it does not merely move the same orchestration elsewhere.
- The project delivery workspace is a product module; its internal sections are implementation modules. The useful interface for callers and tests is the workspace route and rendered behavior.
- The cleanup complements the Pipeline runtime snapshot work. The snapshot module owns current Pipeline runtime interpretation; the workspace owns project navigation and section composition.
- The existing acceptance record includes the old-to-new behavior mapping, route coverage, keyboard regressions, full test results, and browser smoke evidence.
