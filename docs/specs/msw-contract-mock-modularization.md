# 按契约域精简 MSW mock module

## Problem Statement

前端的 MSW mock 已经覆盖登录、项目、Pipeline、Build、Agent、Artifact、设置、审计和管理流程，但这些契约路由集中在一个大型 handlers implementation 中，fixture 状态又集中在一个大型 db implementation 中，动态构建生命周期另有 engine implementation。一次页面行为通常需要在 handler、fixture 查询/变更和动态 engine 合并之间来回追踪。

这让 mock 的 interface 变得浅而宽：新增或修改一个契约域时，维护者必须理解大量无关域的 guard、错误序列化、DTO 派生和状态合并规则；测试失败时难以判断是契约路由、fixture 状态还是动态构建生命周期出了问题。大型共享可变 fixture 还会让测试顺序、演示状态和跨域副作用更难定位。

ADR-0024 已经规定 MSW 是浏览器 demo 与 Vitest node 测试共用的网络层契约 seam，#144 已经建立前后端接口清单防漂移检查。本项要解决的是 mock implementation 的深度、locality 和可维护性，不改变这一契约 seam，也不把 mock 变成第二套业务实现。

## Solution

保留 `createHandlers(options)` 作为唯一外部 mock seam，继续由浏览器 worker 和 Vitest node 模式共同调用。将内部实现按契约域收敛为少量 adapters：认证与会话、项目与成员、Pipeline 与 Build、Agent、Artifact 与构建数据设置、全局管理与实例设置。共享的认证 guard、角色判定、错误响应、分页/排序、fixture 与动态构建合并策略由内部策略 module 提供。

动态构建 engine 继续保持独立的生命周期 module，负责触发、排队、运行、终态、产物和日志订阅；契约域 adapter 通过窄的内部调用使用它，不把构建生命周期重新复制进 handlers。页面、API client、MSW worker/node 配置和既有 URL/响应契约保持不变。

迁移采用 expand–contract：先建立内部 adapter 注册和共享策略，保持所有旧 handler 行为可用；再按契约域迁移 handlers 与 fixture 调用；最后删除旧的跨域 helper、重复序列化和未使用导出。每个阶段都通过现有契约测试保持绿色。

## User Stories

1. As a frontend developer, I want browser demo and Vitest node tests to keep using the same mock entry point, so that a behavior verified in tests is the behavior shown in demo mode.
2. As a frontend developer, I want a change to the Project contract to be localized to the Project adapter and its tests, so that unrelated Pipeline and Agent mock behavior is not at risk.
3. As a frontend developer, I want a change to the Pipeline or Build contract to be localized to the Pipeline/Build adapter and lifecycle integration, so that I can reason about dynamic build behavior without reading all admin handlers.
4. As a maintainer, I want shared authentication and role policy to be defined once, so that 401/403 behavior does not drift across contract domains.
5. As a maintainer, I want shared error serialization to be defined once, so that API client error handling sees the same response shape everywhere.
6. As a maintainer, I want fixture reads and writes to have explicit domain ownership, so that a test mutation cannot silently modify an unrelated domain’s state.
7. As a test author, I want contract tests to exercise the real HTTP client through MSW, so that tests verify URL, method, query, request body, response shape, and user-visible behavior together.
8. As a test author, I want domain contract tests to be discoverable by adapter domain, so that a failing test points to a small implementation area.
9. As a demo user, I want dynamic builds to continue moving from queued to running to terminal, so that the demo still shows a believable build lifecycle after modularization.
10. As a demo user, I want build logs and artifacts to remain connected to the dynamic Build, so that the Build detail and log experience remains coherent.
11. As a demo user, I want project, Pipeline, Agent, Artifact, settings, audit, and user flows to retain their current fixture density and status matrix, so that modularization does not reduce product coverage.
12. As a frontend developer, I want error-demo, empty, permission-limited, unavailable, and validation fixtures to keep their current semantics, so that page error and empty states remain testable.
13. As a frontend developer, I want setup and initialized-instance modes to remain selectable through existing mock options, so that setup tests and browser demo tests do not need separate mock systems.
14. As a maintainer, I want fixture reset and mutation behavior to be deterministic per test environment, so that test order does not become a hidden dependency.
15. As a maintainer, I want dynamic engine state to be explicitly merged with fixture state at the adapter seam, so that same-number reruns and deletions have one precedence rule.
16. As a maintainer, I want Artifact and log archive availability to preserve their existing independent states, so that mock simplification does not conflate build outcome with storage availability.
17. As a maintainer, I want secrets and credentials to remain write-only and redacted in responses, so that mock refactoring cannot accidentally expose sensitive fixture values.
18. As a maintainer, I want authorization behavior to remain aligned with the real Server role model, so that the mock does not make forbidden mutations appear valid.
19. As a maintainer, I want API inventory drift checks to continue working after handler relocation, so that #144 remains the contract safety net.
20. As a reviewer, I want the external `createHandlers` interface and handler lifecycle to remain stable, so that this refactor can be reviewed as an internal deepening rather than a product change.
21. As a reviewer, I want each internal adapter to have at least two real consumers or a clear domain ownership role, so that the refactor does not introduce speculative seams.
22. As a developer, I want a new mock endpoint to have a predictable home and shared policy path, so that future work does not grow another monolithic handler file.
23. As a developer, I want a failing contract test to report the domain and operation involved, so that diagnosis has better locality.
24. As a maintainer, I want the mock implementation to remain replaceable or removable when the real Server endpoint becomes available, so that mock lifecycle rules from ADR-0024 remain intact.
25. As a reviewer, I want the final structure to preserve the single network-layer mock seam and avoid duplicating Server business rules, so that the mock remains a test/demo adapter rather than a second Server.

## Implementation Decisions

- Keep `createHandlers(options)` as the only public construction seam for MSW handlers. Browser worker setup and Vitest node setup continue to call it with their existing authentication and demo options.
- Treat domain adapters as internal implementation modules. They are not new application-facing interfaces and are not imported by views, stores, or API clients.
- Organize internal ownership around these contract domains: auth/session; project/member/SCM; Pipeline/Build and build lifecycle integration; Agent/workspace/cache/upgrade; Artifact/artifact deletion/build storage/log archive; and global admin/instance settings/user/audit.
- Keep dynamic Build lifecycle in the existing engine role. The engine owns temporal transitions, slots, logs, and generated Build state; adapters own HTTP request validation, authorization, response projection, and composition with fixture state.
- Introduce shared internal policy helpers for session lookup, effective role checks, admin checks, common 401/403/404/409/422 responses, validation issue serialization, pagination, and stable sorting. Domain adapters must call these helpers instead of recreating equivalent branches.
- Make fixture access explicit by domain. A domain adapter may read or mutate only the fixture capabilities it owns, with cross-domain reads represented by named composition functions rather than unrestricted access to the entire mutable database module.
- Preserve fixture initialization, deterministic seed generation, demo mode differences, error-demo behavior, empty states, and all existing status matrices. Modularization must not replace realistic fixtures with minimal hand-authored responses.
- Preserve the existing precedence rule when fixture Builds and dynamic Builds overlap: dynamic lifecycle state wins for the same project/Pipeline/build identity, while fixture data remains the fallback source.
- Preserve the current redaction rules for User passwords, PAT values, Secret values, SCM credentials, and storage credentials. No adapter may serialize internal sensitive fields directly.
- Preserve all existing REST methods, paths, query parameters, request bodies, response DTO shapes, status codes, and error payloads. Changes to the REST contract remain outside this refactor and must follow ADR-0024 contract-first work.
- Keep API inventory drift detection from #144 as a separate verification layer. Handler relocation must update the inventory only when the public contract is unchanged and the extractor requires a structural adjustment.
- Use an expand–contract migration: first add adapter composition and shared policy without deleting behavior; then migrate one domain at a time; finally remove obsolete monolithic helpers and direct whole-db access after no consumer remains.
- Keep the migration order from low temporal coupling to high temporal coupling: shared policy/response helpers; auth/session; project/member; Agent/admin/settings; Artifact/storage/log archive; Pipeline/Build integration with engine; final handler registry cleanup.
- Keep the external MSW lifecycle unchanged: production builds do not include MSW by default; explicit mock development and isolated frontend tests continue to opt in.
- Do not add a new persistent data model, Server endpoint, browser storage layer, or frontend state store. This is an internal adapter/depth refactor.
- The final handler registry should make the domain ownership of each route visible while retaining one composed handler list passed to MSW.
- The module interface remains the network seam: request in through MSW, response out according to the existing API contract. Internal adapter tests may use pure fixtures only for policy helpers, but endpoint behavior must be verified through the real HTTP client and MSW.

## Testing Decisions

- The primary test surface is the composed `createHandlers` seam exercised through the real HTTP client. Tests must assert external HTTP and user-visible behavior, not private adapter names or fixture map layout.
- Preserve the existing contract test families for auth/admin, projects, Pipelines, storage/settings, artifacts, log archives, deletions, and upgrade flows. Move tests with their domain adapter while retaining their request/response assertions.
- Add policy-focused tests for common authentication, effective role, forbidden mutation, validation error, redaction, pagination, and stable sorting behavior where those policies become shared internal helpers.
- Add composition tests proving fixture-only reads, dynamic-only reads, and fixture-plus-dynamic merges return the same public DTOs and precedence as before.
- Add regression tests for dynamic lifecycle integration: trigger, queued-to-running transition, terminal completion, cancellation, from-failed rerun, artifact availability, and log subscription continuity.
- Add regression tests for cross-domain behavior already covered by current handlers: project deletion and deletion jobs, project-level artifacts, storage settings affecting artifact behavior, audit entries from security actions, and effective role changes after membership mutation.
- Add redaction tests proving secrets, passwords, PAT values, SCM credentials, and storage credentials never appear in public responses or error payloads.
- Add a handler inventory test proving every composed route remains represented once and that relocation does not create duplicate method/path registrations.
- Keep API inventory drift checks from #144 in the final validation. A route move with identical public shape must produce no new drift report.
- Use shared MSW lifecycle setup and deterministic fixture reset. Do not introduce per-test fetch mocks, direct handler invocation as the main assertion, or a second fixture database.
- Run typecheck, full Vitest, API inventory check, i18n check, production build, and the existing browser smoke/demo paths. Smoke must include login, project/Pipeline browsing, dynamic Build progression, artifacts/logs, settings, and at least one admin mutation.
- Success means the refactor produces the same public contract and externally observable demo/test behavior while reducing cross-domain coupling and making a failing test’s ownership clear.

## Out of Scope

- No new REST endpoint, response field, status code, database schema, or Server behavior.
- No replacement of MSW, Vitest, Playwright, or the existing API client.
- No change to ADR-0024’s single network-layer mock seam or its handler lifecycle.
- No redesign of the frontend UI, Pipeline runtime snapshot module, Project delivery workspace, or Build detail interface.
- No attempt to make fixtures a full Server domain model or reproduce every Server invariant.
- No cross-browser persistence, fixture authoring UI, or live backend synchronization.
- No removal of dynamic Build lifecycle, log SSE simulation, artifact simulation, or error/empty fixtures.
- No automatic cleanup of unrelated stale dependencies or broad file naming refactors without behavioral value.
- No new public adapter interface for views, stores, or API clients.

## Further Notes

- This refactor follows the completed #144 contract inventory work; #144 remains the public route/method drift guard and is not replaced.
- The deletion test applies to the current large helpers: deleting them after the migration should remove cross-domain coupling rather than push the same branching into each adapter.
- One adapter means a hypothetical seam; the internal domain adapters become real seams only when they own multiple routes and tests. Keep the composed `createHandlers` interface as the one seam callers and page tests cross.
- A useful review measure is locality: a change to one contract domain should touch its adapter, relevant fixture capability, and domain tests, while shared policy changes should make their impacted consumers explicit.
- The initial goal is structural clarity and test diagnosis. Runtime performance is secondary; the mock must remain deterministic and sufficiently realistic for design review and smoke tests.
