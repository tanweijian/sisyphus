import { runtimeFields, validRuntimePolicy } from '@/api/runtimePolicy'
// MSW 契约 handlers（ADR-0024，票 #101）：严格按前端 api 层类型/ADR-0005 REST
// 契约实现「登录 → 概览 → 项目/流水线 → 构建列表/详情/产物 → Agent 清单」
// 核心链路 + 触发/取消/重跑。同一套 handlers 供 dev worker（authEnforced=true，
// 会话 cookie 生效）与 vitest node 模式（authEnforced=false，直连不校验）。
//
// - 后端每就绪一个端点即删除对应 handler（ADR-0024 handler 生命周期）；创建期
//   SCM 探测是 demo-only 例外（票 #138）：真实后端虽已就绪，demo 仍需 MSW 闭环。
// - 动态构建走 engine.ts；fixture 构建走 db.ts；两者在列表/详情处合并
//   （同号动态优先——from_failed 重跑会以动态态接管同号构建）。
// - 错误态 fixture：`error-demo` 项目全部端点 500；概览支持 `?_mock_error=1`。
// - 机密/审计（spec #110）：机密只记名不记值（PUT value 即弃）、审计仅安全
//   事件；页面动作同步落审计条目（ADR-0015 语义闭环）。

import { http, HttpResponse, delay } from 'msw'
import { artifactTransferFields, artifactTransferValidationIssues } from '@/utils/artifactTransferSettings'

import { AUDIT_EVENTS, type AuditEventDto, type BuildStatusDto } from '@/api/types'
import type {
  AgentResponse,
  BuildAcceptedResponse,
  BuildListResponse,
  BuildSummaryResponse,
  CreatedAgentResponse,
  DeletionJobResponse,
  MemberAssignment,
  ProjectResponse,
  UpdateProjectRequest,
} from '@/api/types'
import type { Pipeline as ModelPipelineDef } from '@/model/pipeline'
import { validatePipeline } from '@/model/validate'
import * as db from './db'
import { storageCandidate } from './buildStorage'
import type { BuildStorageView } from '@/api/types'
import {
  createMockPolicy,
  jsonError,
  parseOffsetPage,
  paginate,
  paginatePage,
  stableSortByUpdatedAt,
  stableSort,
  validationError,
} from './policy'
import { createDomainHandlerRegistry } from './registry'
import { createAuthHandlers } from './adapters/auth'
import { createProjectHandlers } from './adapters/projects'
import {
  allDynamicSummaries,
  cancelBuild,
  dynamicArtifacts,
  dynamicBuild,
  dynamicDetail,
  dynamicSummaries,
  removeBuild as removeDynamicBuild,
  rerunFromFailed,
  triggerBuild,
} from './engine'

/** mock 会话 cookie 名（浏览器态登录/登出/会话恢复）。 */
export const SESSION_COOKIE = 'sisyphus_mock_session'

export interface MockHandlerOptions {
  /** 浏览器 worker：校验 mock 会话 cookie（未登录 401）；vitest node：关闭。 */
  authEnforced: boolean
  /** 浏览器 demo 使用已配置的 S3 fixture；node 保留未配置的入口契约，
   * 一致性端点仍可在 node 中独立验证。 */
  demo?: boolean
}

const sessions = new Set<string>()

const policy = createMockPolicy({
  sessionCookie: SESSION_COOKIE,
  isGlobalAdmin: (user) => db.isGlobalAdmin(user),
  projectExists: (name) => db.PROJECTS.some((project) => project.name === name),
  projectRoleOf: (user, name) => db.projectRoleOf(user, name),
})

const sessionUser = policy.sessionUser
const projectAdminGuard = policy.projectAdminGuard
const globalAdminGuard = policy.globalAdminGuard

/** 会话守卫（authEnforced 时未登录一律 401，与真后端 401 形态一致）。 */
function guard(options: MockHandlerOptions, request: Request) {
  return policy.guard(options.authEnforced, request)
}

/** 错误态 fixture：error-demo 项目全端点 500（演示整页报错/重试）。 */
function isErrorFixture(name: string): boolean {
  return name === 'error-demo'
}

const authFixtures = {
  findUser: (username: string) => db.USERS.find((user) => user.username === username),
  activateInitialRuntimePolicy: (policy: Parameters<typeof db.activateInitialRuntimePolicy>[0]) => db.activateInitialRuntimePolicy(policy),
}

const projectFixtures = {
  listProjects: () => db.PROJECTS,
  appendProject: (project: ProjectResponse) => { db.PROJECTS.push(project) },
  findProject: (name: string) => db.PROJECTS.find((project) => project.name === name),
  projectRoleOf: (user: string, name: string) => db.projectRoleOf(user, name),
  pipelineCountOf: (name: string) => db.pipelineCountOf(name),
  pipelinesForProject: (name: string) => db.PIPELINES.filter((pipeline) => pipeline.project === name),
  enqueueProjectDeletion: (name: string) => db.enqueueProjectDeletion(name),
  listProjectDeletionsAndAdvance: () => db.listProjectDeletionsAndAdvance(),
  retryProjectDeletion: (id: number) => db.retryProjectDeletion(id),
  membersOf: (name: string) => db.membersOf(name),
  unknownMemberOf: (body: MemberAssignment[]) => db.unknownMemberOf(body),
  replaceMembersOf: (name: string, body: MemberAssignment[]) => db.replaceMembersOf(name, body),
  isAnyProjectAdmin: (user: string) => db.isAnyProjectAdmin(user),
  listUsers: () => db.USERS.map((user) => ({ id: user.id, username: user.username })),
  mulberry32: (seed: number) => db.mulberry32(seed),
  updateProject: (name: string, patch: UpdateProjectRequest) => db.updateProject(name, patch),
}

/** fixture + 动态构建合并（同号动态优先——from_failed 重跑以动态态接管）。
 *  构建列表与统计端点共用的单一合并点。 */
function mergedSummaries(project: string, pipeline: string): BuildSummaryResponse[] {
  const byNumber = new Map<number, BuildSummaryResponse>()
  for (const s of [...db.buildSummaries(project, pipeline), ...dynamicSummaries(project, pipeline)]) {
    byNumber.set(s.number, s)
  }
  return [...byNumber.values()]
}

/** 项目级构建聚合：同一 pipeline/number 的动态构建覆盖 fixture，排序与服务端
 * 契约同形（updated_at DESC，pipeline/number 作为稳定次序）。 */
function mergedProjectSummaries(project: string): BuildSummaryResponse[] {
  const byRef = new Map<string, BuildSummaryResponse>()
  for (const summary of db.projectBuildSummaries(project)) {
    byRef.set(`${summary.pipeline_name}#${summary.number}`, summary)
  }
  for (const dynamic of allDynamicSummaries()) {
    if (dynamic.project === project) {
      byRef.set(`${dynamic.pipeline}#${dynamic.summary.number}`, dynamic.summary)
    }
  }
  return [...byRef.values()]
}

export function createHandlers(options: MockHandlerOptions) {
  const authStorage = { effectiveStorage: { build_data_backend: options.demo ? 's3' : 'local', s3: options.demo ? { ...db.DEMO_S3_BACKEND, ca_path: null, credentials_configured: true } : null } as BuildStorageView, savedStorage: undefined as unknown as BuildStorageView, savedCredentialsChanged: false }
  authStorage.savedStorage = structuredClone(authStorage.effectiveStorage)
  const storageState = () => {
    const pending_restart: string[] = []
    if (authStorage.savedStorage.build_data_backend !== authStorage.effectiveStorage.build_data_backend) pending_restart.push('build_data_backend')
    if (JSON.stringify(authStorage.savedStorage.s3) !== JSON.stringify(authStorage.effectiveStorage.s3) || authStorage.savedCredentialsChanged) pending_restart.push('s3')
    const connection = authStorage.effectiveStorage.s3
    return { configured: connection != null, ...(connection ? { config: { endpoint: connection.endpoint, region: connection.region, bucket: connection.bucket, prefix: connection.prefix, path_style: connection.path_style } } : {}), saved: authStorage.savedStorage, effective: authStorage.effectiveStorage, pending_restart, restart_required: pending_restart.length > 0 }
  }
  const authState = { setupReady: false, setupStarted: false, setupBackend: 'unselected' as 'unselected' | 'sqlite' | 'postgresql', setupFailed: false, setupPostgres: { host: '', port: 5432, database: '', username: '', password: '', tls: 'verify-full', ca_path: '' }, setupAuthorized: false, setupCompleted: false }
  const h = {
    ...createAuthHandlers({ options, sessions, sessionUser, jsonError, sessionCookie: SESSION_COOKIE, state: authState, fixtures: authFixtures, initialization: { storage: authStorage, storageCandidate } }),
    ...createProjectHandlers({ fixtures: projectFixtures, sessionUser, guard: (request) => guard(options, request), jsonError, validationError, globalAdminGuard, projectAdminGuard, isErrorFixture, mergedSummaries }),
    smtpSettingsGet: http.get('/api/v1/config/smtp', ({ request }) => {
      const denied = guard(options, request) ?? globalAdminGuard(request)
      return denied ?? HttpResponse.json(db.getSmtpSettings())
    }),
    smtpSettingsPut: http.put('/api/v1/config/smtp', async ({ request }) => {
      const denied = guard(options, request) ?? globalAdminGuard(request)
      if (denied) return denied
      let body: unknown
      try { body = await request.json() } catch { return jsonError(422, 'VALIDATION_FAILED', 'SMTP 配置必须是 JSON 对象') }
      if (typeof body !== 'object' || body === null || Array.isArray(body)) return jsonError(422, 'VALIDATION_FAILED', 'SMTP 配置必须是 JSON 对象')
      const v = body as Record<string, unknown>
      if (Object.keys(v).some(key => !['host', 'port', 'username', 'password', 'tls', 'from_address'].includes(key))) return jsonError(422, 'VALIDATION_FAILED', '禁止未知字段')
      const errors: { path: string; message: string }[] = []
      if (typeof v.host !== 'string' || !v.host.trim()) errors.push({ path: 'host', message: 'SMTP 主机不能为空' })
      if (typeof v.port !== 'number' || !Number.isInteger(v.port) || v.port < 1 || v.port > 65535) errors.push({ path: 'port', message: '端口须在 1..=65535' })
      if (typeof v.from_address !== 'string' || !v.from_address.trim()) errors.push({ path: 'from_address', message: '发件人地址不能为空' })
      if (!['none', 'starttls', 'implicit'].includes(String(v.tls))) errors.push({ path: 'tls', message: '连接加密模式无效' })
      for (const field of ['username', 'password']) if (v[field] != null && typeof v[field] !== 'string') errors.push({ path: field, message: '必须是字符串或 null' })
      if (errors.length) return validationError(errors, 'SMTP 配置校验失败')
      return HttpResponse.json(db.saveSmtpSettings(body as import('@/api/types').SmtpConfigRequest, sessionUser(request) ?? 'admin'))
    }),
    artifactTransferSettingsGet: http.get('/api/v1/config/artifact-transfer', ({ request }) => {
      const denied = guard(options, request) ?? globalAdminGuard(request)
      return denied ?? HttpResponse.json(db.getArtifactTransferSettings())
    }),
    artifactTransferSettingsPut: http.put('/api/v1/config/artifact-transfer', async ({ request }) => {
      const denied = guard(options, request) ?? globalAdminGuard(request)
      if (denied) return denied
      let body: unknown
      try { body = await request.json() } catch { return jsonError(422, 'VALIDATION_FAILED', '设置必须是 JSON 对象') }
      if (typeof body !== 'object' || body === null || Array.isArray(body)) return jsonError(422, 'VALIDATION_FAILED', '设置必须是 JSON 对象')
      const values = body as Record<string, unknown>
      if (Object.keys(values).length !== artifactTransferFields.length || artifactTransferFields.some(({ field }) => !(field in values))) return jsonError(422, 'VALIDATION_FAILED', '必须提供六个整数字节字段，禁止未知字段')
      const errors = artifactTransferValidationIssues(values).map(({ path, message }) => ({ path, message: message === 'invalidCombination' ? '单文件限额不得大于单任务发布限额' : '须为允许范围内的整数字节数' }))
      if (errors.length) return validationError(errors, '产物传输设置校验失败')
      return HttpResponse.json(db.saveArtifactTransferSettings(body as import('@/api/types').ArtifactTransferLimits, sessionUser(request) ?? 'admin'))
    }),
    instanceSettingsGet: http.get('/api/v1/config/instance', ({ request }) => {
      const denied = guard(options, request) ?? globalAdminGuard(request)
      return denied ?? HttpResponse.json(db.getInstanceSettings())
    }),
    instanceSettingsPut: http.put('/api/v1/config/instance', async ({ request }) => {
      const denied = guard(options, request) ?? globalAdminGuard(request)
      if (denied) return denied
      let body: unknown
      try { body = await request.json() } catch { return jsonError(422, 'VALIDATION_FAILED', '设置必须是 JSON 对象') }
      if (typeof body !== 'object' || body === null || Array.isArray(body)) return jsonError(422, 'VALIDATION_FAILED', '设置必须是 JSON 对象')
      const values = body as Record<string, unknown>
      const security = values.registration_enabled != null || values.metrics_auth != null
      const runtime = values.runtime != null
      if (Object.keys(values).some(key => !['registration_enabled', 'metrics_auth', 'runtime'].includes(key)) || (!security && !runtime) ||
          (security && (typeof values.registration_enabled !== 'boolean' || typeof values.metrics_auth !== 'boolean'))) return jsonError(422, 'VALIDATION_FAILED', '必须提供完整的设置组，禁止未知字段')
      if (runtime && (typeof values.runtime !== 'object' || Array.isArray(values.runtime) ||
          Object.keys(values.runtime as object).length !== 4 || Object.keys(values.runtime as object).some(key => !(runtimeFields as readonly string[]).includes(key)) ||
          !validRuntimePolicy(values.runtime as import('@/api/types').RuntimePolicy))) return jsonError(422, 'VALIDATION_FAILED', '运行策略超出有效范围')
      const update = { ...(security ? { registration_enabled: values.registration_enabled, metrics_auth: values.metrics_auth } : {}), ...(runtime ? { runtime: values.runtime } : {}) }
      return HttpResponse.json(db.saveInstanceSettings(update as import('@/api/types').InstanceSettingsUpdate, sessionUser(request) ?? 'admin'))
    }),
    // ----- 认证（后端 api/auth.rs，ADR-0014）-----
    agentCreate: http.post('/api/v1/agents', async ({ request }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      await delay(250)
      const body = (await request.json()) as {
        name?: string
        custom_labels?: string[]
        max_concurrency?: number
      }
      const name = body.name?.trim() || `build-${db.AGENTS.length + 1}`
      const agent: AgentResponse = {
        name,
        online: false,
        disabled: false,
        system_labels: ['linux', 'docker'],
        custom_labels: body.custom_labels ?? [],
        max_concurrency: body.max_concurrency ?? 4,
        active_jobs: 0,
        last_seen_at: null,
        disk_usage: null,
        agent_version: null,
        version_compatible: true,
        draining: false,
        upgrade_phase: null,
        upgrade_error: null,
        // 未上线无心跳：利用率无值（「—」路径，契约票 #102）。
        cpu_usage: null,
        memory_usage: null,
        created_at: Date.now(),
        updated_at: Date.now(),
      }
      db.AGENTS.push(agent)
      // token 与注册码明文仅此一次返回（ADR-0010）。
      return HttpResponse.json(
        {
          token: `sis_${Array.from({ length: 43 }, () => 'abcdefghijklmnopqrstuvwxyz234567'[Math.floor(Math.random() * 32)]).join('')}`,
          register_code: `sisyphus register ${name} --code ${Math.random().toString(36).slice(2, 10).toUpperCase()}`,
          agent,
        } satisfies CreatedAgentResponse,
        { status: 201 },
      )
    }),

    overview: http.get('/api/v1/overview', async ({ request }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      await delay(200)
      if (new URL(request.url).searchParams.get('_mock_error') === '1') {
        return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
      }
      // 契约票 #104（W4）：快照合并动态构建（最近构建可见排队/运行中动态态，
      // 队列深度同口径）——触发成功后前端刷新快照即见新构建（W2 闭环）。
      return HttpResponse.json(db.overviewSnapshot(allDynamicSummaries()))
    }),

    // ----- 收藏流水线（契约票 #104，W8 裁定；用户级，按会话用户归属）-----
    favoritesList: http.get('/api/v1/user/pipeline-favorites', async ({ request }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      await delay(150)
      const user = sessionUser(request) ?? 'admin'
      return HttpResponse.json(
        db.favoritesOf(user).map((f) =>
          db.favoriteResponse(
            f,
            db.latestBuildOf(mergedSummaries(f.project, f.pipeline)),
          ),
        ),
      )
    }),

    favoriteAdd: http.put(
      '/api/v1/user/pipeline-favorites/:project/:pipeline',
      async ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        await delay(150)
        const user = sessionUser(request) ?? 'admin'
        const ok = db.addFavorite(user, String(params.project), String(params.pipeline))
        if (!ok) return jsonError(404, 'NOT_FOUND', '流水线不存在')
        return new HttpResponse(null, { status: 204 })
      },
    ),

    favoriteRemove: http.delete(
      '/api/v1/user/pipeline-favorites/:project/:pipeline',
      async ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        await delay(150)
        const user = sessionUser(request) ?? 'admin'
        db.removeFavorite(user, String(params.project), String(params.pipeline))
        return new HttpResponse(null, { status: 204 })
      },
    ),

    // ----- 项目详情 / 编辑 / 成员 / 用户目录 / SCM 凭据（票 #108；成员+凭据
    //       端点属后端 members.rs/scm.rs 既有 REST 面，编辑项目为契约先行——
    //       本票即契约冻结点，后端阶段照单实现）-----
    pipelineDefinition: http.get(
      '/api/v1/projects/:name/pipelines/:pipeline',
      async ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        await delay(120)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        // viewer 档（server policy.rs 判定序列同形）：无成员角色与项目不存在同形 404。
        const user = sessionUser(request) ?? 'admin'
        if (db.projectRoleOf(user, name) == null) {
          return jsonError(404, 'NOT_FOUND', '项目不存在')
        }
        const stored = db.getPipelineDefinition(name, pipeline)
        if (stored == null) return jsonError(404, 'NOT_FOUND', '流水线不存在')
        return HttpResponse.json({
          definition: stored.definition,
          revision: stored.revision,
          operator: stored.operator,
          updated_at: stored.updated_at,
        })
      },
    ),

    // ----- Pipeline 定义保存（票 #109 编辑器闭环）：admin 档守卫 + model 校验
    // 422 整组透传 + overlay 持久化（保存→重载 revision 递增演示闭环）-----
    pipelineDefinitionSave: http.put(
      '/api/v1/projects/:name/pipelines/:pipeline',
      async ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        await delay(200)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        const user = sessionUser(request) ?? 'admin'
        // admin 档守卫（server pipelines.rs RequireAdmin 同形）：无角色 404 同形
        // （不泄露存在性）/ 档位不足 403。
        const deniedAdmin = projectAdminGuard(user, name)
        if (deniedAdmin != null) return deniedAdmin
        // 形态错也是校验失败（server parse_body 同形：path="$"），不落 model 校验。
        const body = (await request.json()) as ModelPipelineDef
        if (
          body == null ||
          !Array.isArray(body.parameters) ||
          !Array.isArray(body.env) ||
          !Array.isArray(body.stages)
        ) {
          return validationError([{ path: '$', message: '请求体形态不符 model Pipeline' }])
        }
        // model 校验失败 422 整组透传（与前端本地校验同一 TS 端口——单一事实源，
        // server InvalidDefinition 同义；ValidationError 的 code 字段经
        // validationError 剥离，响应形态与 server ValidationIssue 同形）。
        const errors = validatePipeline(body)
        if (errors.length > 0) {
          return validationError(errors)
        }
        // 检查到写入之间不得 await：与服务端单条 INSERT 的原子首建同义。
        if (request.headers.get('If-None-Match')?.trim() === '*' && db.getPipelineDefinition(name, pipeline) != null) {
          return jsonError(412, 'PRECONDITION_FAILED', `流水线 ${name}/${pipeline} 已存在`)
        }
        const stored = db.savePipelineDefinition(name, pipeline, body, user)
        return HttpResponse.json({
          revision: stored.revision,
          operator: stored.operator,
          updated_at: stored.updated_at,
        })
      },
    ),

    // ----- 流水线清单（契约票 #105，P1 裁定：跨项目权威清单，替代前端探测）-----
    pipelinesList: http.get('/api/v1/pipelines', async ({ request }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      await delay(150)
      return HttpResponse.json(db.pipelineListItemsFor(sessionUser(request) ?? 'admin'))
    }),

    // ----- 流水线统计（契约票 #102：fixture + 动态合并聚合，口径同构建列表）-----
    pipelineStats: http.get(
      '/api/v1/projects/:name/pipelines/:pipeline/stats',
      async ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        await delay(120)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        if (db.findPipeline(name, pipeline) == null) {
          return jsonError(404, 'NOT_FOUND', '流水线不存在')
        }
        const url = new URL(request.url)
        const rawWindow = url.searchParams.get('window')
        // 窗口钳制单点在 db.pipelineStatsFrom（缺省/非数值 → 缺省 20；越界 → 边界）。
        const window =
          rawWindow != null && rawWindow !== '' ? Number(rawWindow) : db.STATS_WINDOW_DEFAULT
        const all = mergedSummaries(name, pipeline)
        return HttpResponse.json(db.pipelineStatsFrom(all, all.length, window))
      },
    ),

    // ----- 构建（后端 api/builds.rs，ADR-0006/0008/0013）-----
    projectBuildList: http.get('/api/v1/projects/:name/builds', async ({ request, params }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      const name = String(params.name)
      await delay(150)
      if (isErrorFixture(name)) {
        return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
      }
      if (!db.PROJECTS.some((project) => project.name === name) || db.projectRoleOf(sessionUser(request) ?? 'admin', name) == null) {
        return jsonError(404, 'NOT_FOUND', '项目不存在')
      }
      const url = new URL(request.url)
      const statusParam = url.searchParams.get('status')
      const validStatuses: BuildStatusDto[] = ['queued', 'running', 'succeeded', 'failed', 'cancelled', 'timeout']
      if (statusParam != null && statusParam !== '' && !validStatuses.includes(statusParam as BuildStatusDto)) {
        return validationError([{ path: 'status', message: `未知状态：${statusParam}` }])
      }
      const pageRaw = Number(url.searchParams.get('page') ?? '1')
      const limitRaw = Number(url.searchParams.get('limit') ?? '20')
      if (!Number.isInteger(pageRaw) || pageRaw < 1 || !Number.isInteger(limitRaw) || limitRaw < 1 || limitRaw > 100) {
        return validationError([{ path: pageRaw < 1 ? 'page' : 'limit', message: '分页参数非法' }])
      }
      const pipeline = url.searchParams.get('pipeline')?.trim() || null
      const all = mergedProjectSummaries(name)
        .filter((summary) => pipeline == null || summary.pipeline_name === pipeline)
        .filter((summary) => statusParam == null || statusParam === '' || summary.status === statusParam)
      const sorted = stableSortByUpdatedAt(all, [
        (a, b) => b.pipeline_name.localeCompare(a.pipeline_name),
        (a, b) => b.number - a.number,
      ])
      const items = paginatePage(sorted, pageRaw, limitRaw)
      return HttpResponse.json({ items, total: sorted.length, page: pageRaw, limit: limitRaw } satisfies BuildListResponse)
    }),
    buildList: http.get(
      '/api/v1/projects/:name/pipelines/:pipeline/builds',
      async ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        await delay(150)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        if (db.findPipeline(name, pipeline) == null) {
          return jsonError(404, 'NOT_FOUND', '流水线不存在')
        }
        const url = new URL(request.url)
        const statusParam = url.searchParams.get('status')
        const status = (statusParam === '' || statusParam == null ? null : statusParam) as
          | BuildStatusDto
          | null
        const page = Math.max(1, Number(url.searchParams.get('page') ?? '1'))
        const limit = Math.min(200, Math.max(1, Number(url.searchParams.get('limit') ?? '20')))

        const all = mergedSummaries(name, pipeline)
          .filter((s) => status == null || s.status === status)
        const sorted = stableSort(all, (a, b) => b.number - a.number)
        const items = paginatePage(sorted, page, limit)
        return HttpResponse.json({
          items,
          total: sorted.length,
          page,
          limit,
        } satisfies BuildListResponse)
      },
    ),

    buildDetail: http.get(
      '/api/v1/projects/:name/pipelines/:pipeline/builds/:number',
      async ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        const number = Number(params.number)
        await delay(120)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        const dyn = dynamicDetail(name, pipeline, number)
        if (dyn != null) return HttpResponse.json(dyn)
        const detail = db.buildDetailOf(name, pipeline, number)
        if (detail == null) return jsonError(404, 'NOT_FOUND', '构建不存在')
        return HttpResponse.json(detail)
      },
    ),

    trigger: http.post(
      '/api/v1/projects/:name/pipelines/:pipeline/builds',
      async ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        await delay(250)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        const body = (await request.json().catch(() => ({}))) as {
          params?: Record<string, string>
        }
        const accepted = triggerBuild(name, pipeline, {
          params: body.params,
          triggerBy: sessionUser(request) ?? 'admin',
        })
        if (accepted == null) return jsonError(404, 'NOT_FOUND', '流水线不存在')
        return HttpResponse.json(accepted, { status: 202 })
      },
    ),

    cancel: http.post(
      '/api/v1/projects/:name/pipelines/:pipeline/builds/:number/cancel',
      async ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        const number = Number(params.number)
        await delay(200)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        // 动态构建：排队/运行置 cancelled（活跃日志流推 job_end 终态关流）；
        // fixture 构建：queued/running 迁移 cancelled 终态，终态幂等 202。
        const dyn = cancelBuild(name, pipeline, number)
        if (dyn != null) return HttpResponse.json(dyn, { status: 202 })
        const summary = db.cancelFixtureBuild(name, pipeline, number)
        if (summary == null) return jsonError(404, 'NOT_FOUND', '构建不存在')
        return HttpResponse.json(
          {
            number: summary.number,
            build_id: summary.number,
            attempt: summary.attempt,
            status: summary.status,
          } satisfies BuildAcceptedResponse,
          { status: 202 },
        )
      },
    ),

    rerun: http.post(
      '/api/v1/projects/:name/pipelines/:pipeline/builds/:number/rerun',
      async ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        const number = Number(params.number)
        await delay(250)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        const body = (await request.json().catch(() => ({}))) as { mode?: string }
        if (body.mode === 'from_failed') {
          const current = dynamicBuild(name, pipeline, number) ?? db.buildSummaryAt(name, pipeline, number)
          const status = current?.status ?? null
          if (status !== 'failed') {
            return jsonError(409, 'CONFLICT', '仅失败终态可从失败任务重跑')
          }
          const accepted = rerunFromFailed(name, pipeline, number, sessionUser(request) ?? 'admin')
          if (accepted == null) return jsonError(404, 'NOT_FOUND', '构建不存在')
          return HttpResponse.json(accepted, { status: 202 })
        }
        // from_scratch：从头重跑 = 新号触发。
        const accepted = triggerBuild(name, pipeline, { triggerBy: sessionUser(request) ?? 'admin' })
        if (accepted == null) return jsonError(404, 'NOT_FOUND', '流水线不存在')
        return HttpResponse.json(accepted, { status: 202 })
      },
    ),

    removeBuild: http.delete(
      '/api/v1/projects/:name/pipelines/:pipeline/builds/:number',
      async ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        const number = Number(params.number)
        await delay(200)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        const live = dynamicDetail(name, pipeline, number)
        if (live != null && (live.status === 'queued' || live.status === 'running')) {
          return jsonError(409, 'CONFLICT', '运行中/排队的构建不可删除')
        }
        const removed =
          db.deleteBuildRecord(name, pipeline, number) ||
          dynamicBuild(name, pipeline, number) != null
        if (!removed) return jsonError(404, 'NOT_FOUND', '构建不存在')
        removeDynamicBuild(name, pipeline, number)
        // 成功 204：该构建的日志与产物全删、列表/详情/产物随之不可见
        // （fixture 记录保留在源数据，mock 可见面摘除——ADR-0013 语义）。
        return new HttpResponse(null, { status: 204 })
      },
    ),

    artifactSets: http.get(
      '/api/v1/projects/:name/pipelines/:pipeline/builds/:number/artifact-sets',
      async ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        const number = Number(params.number)
        await delay(120)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        if (db.buildSummaryAt(name, pipeline, number) == null) {
          return jsonError(404, 'NOT_FOUND', '构建不存在')
        }
        return HttpResponse.json({ items: db.artifactSetsOf(name, pipeline, number) })
      },
    ),

    artifactSetDelete: http.delete(
      '/api/v1/projects/:name/pipelines/:pipeline/builds/:number/artifact-sets/:setId',
      async ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        const number = Number(params.number)
        const setId = Number(params.setId)
        const adminDenied = projectAdminGuard(sessionUser(request) ?? 'admin', name)
        if (adminDenied != null) return adminDenied
        await delay(120)
        const build = db.buildSummaryAt(name, pipeline, number)
        if (build == null) return jsonError(404, 'NOT_FOUND', '构建不存在')
        if (build.status === 'queued' || build.status === 'running') {
          return jsonError(409, 'CONFLICT', '构建运行中/排队中，不可删除产物集')
        }
        if (!db.deleteArtifactSet(name, pipeline, number, setId)) {
          return jsonError(404, 'NOT_FOUND', '产物集不存在')
        }
        const now = Date.now()
        const projectId = db.PROJECTS.find((project) => project.name === name)?.id ?? 0
        return HttpResponse.json(
          {
            id: 1_000_000 + setId,
            project_id: projectId,
            project_name: name,
            scope: 'set',
            state: 'queued',
            pipeline_name: pipeline,
            build_number: number,
            set_id: setId,
            attempts: 0,
            last_error: null,
            created_at: now,
            updated_at: now,
          } satisfies DeletionJobResponse,
          { status: 202 },
        )
      },
    ),

    artifactSetFile: http.get(
      '/api/v1/projects/:name/pipelines/:pipeline/builds/:number/artifact-sets/:setId/file',
      ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        const number = Number(params.number)
        const setId = Number(params.setId)
        const set = db.artifactSetOf(name, pipeline, number, setId)
        if (set == null) return jsonError(404, 'NOT_FOUND', '产物集不存在')
        if (set.set.state !== 'ready') return jsonError(404, 'NOT_FOUND', '产物集不存在')
        const path = new URL(request.url).searchParams.get('path')
        const entry = set.entries.find((candidate) => candidate.path === path)
        if (entry == null || entry.kind !== 'file') return jsonError(404, 'NOT_FOUND', '产物文件不存在')
        if (entry.state !== 'ready') return jsonError(409, 'CONFLICT', '产物正文尚未就绪')
        const filename = entry.path.split('/').pop() ?? 'artifact.bin'
        return new HttpResponse(`demo artifact set ${setId}: ${entry.path}`, {
          status: 200,
          headers: {
            'Content-Type': 'application/octet-stream',
            'Content-Disposition': `attachment; filename="${filename}"`,
          },
        })
      },
    ),

    artifacts: http.get(
      '/api/v1/projects/:name/pipelines/:pipeline/builds/:number/artifacts',
      async ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        const number = Number(params.number)
        await delay(120)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        const dyn = dynamicArtifacts(name, pipeline, number)
        if (dyn != null) return HttpResponse.json({ items: dyn })
        if (db.buildSummaryAt(name, pipeline, number) == null) {
          return jsonError(404, 'NOT_FOUND', '构建不存在')
        }
        return HttpResponse.json({ items: db.artifactsOf(name, pipeline, number) })
      },
    ),

    artifactDownload: http.get(
      '/api/v1/projects/:name/pipelines/:pipeline/builds/:number/artifacts/:artifact',
      ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        if (isErrorFixture(String(params.name))) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        return new HttpResponse(`mock artifact: ${String(params.artifact)}`, {
          status: 200,
          headers: {
            'Content-Type': 'application/octet-stream',
            'Content-Disposition': `attachment; filename="${String(params.artifact)}"`,
          },
        })
      },
    ),

    // ----- 项目产物异步删除队列（后端 api/deletions.rs，票 #128/#140）-----
    artifactDeletions: http.get(
      '/api/v1/projects/:name/artifact-deletions',
      async ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        const name = String(params.name)
        await delay(120)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        const user = sessionUser(request) ?? 'admin'
        const deniedAdmin = projectAdminGuard(user, name)
        if (deniedAdmin != null) return deniedAdmin
        return HttpResponse.json({ items: db.artifactDeletionJobsOf(name) })
      },
    ),

    artifactDeletionRetry: http.post(
      '/api/v1/projects/:name/artifact-deletions/:id/retry',
      async ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        const name = String(params.name)
        await delay(160)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        const user = sessionUser(request) ?? 'admin'
        const deniedAdmin = projectAdminGuard(user, name)
        if (deniedAdmin != null) return deniedAdmin
        const job = db.retryArtifactDeletion(name, Number(params.id))
        if (job == null) return jsonError(404, 'NOT_FOUND', '删除任务不存在')
        return HttpResponse.json(job, { status: 202 })
      },
    ),

    // ----- 一级制品库 / S3 配置（票 #122，ADR-0026）-----
    artifactRepository: http.get('/api/v1/artifact-repository', ({ request }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      if (!options.demo) return HttpResponse.json({ available: false, reason: 's3_unconfigured' })
      return HttpResponse.json({
        available: true,
        backend: db.DEMO_S3_BACKEND,
      })
    }),
    artifactRepositoryItems: http.get('/api/v1/artifact-repository/artifacts', ({ request }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      if (!options.demo) return jsonError(409, 'CONFLICT', '未配置 S3 后端，制品库不可用')
      return HttpResponse.json({
        items: [{
          kind: 'set_entry',
          id: 1,
          name: 'app.tgz',
          set_name: 'release',
          path: 'dist/app.tgz',
          size: 4096,
          sha256: 'b'.repeat(64),
          executable: false,
          backend: 's3',
          availability: 'ready',
          created_at: Date.now() - 3600e3,
          source: { project: 'web-app', pipeline: 'release', build: 12, job: 'package', attempt: 1 },
          download_url: '/api/v1/projects/web-app/pipelines/release/builds/12/artifact-sets/1/file?path=dist%2Fapp.tgz',
        }],
        total: 1,
        page: Number(new URL(request.url).searchParams.get('page') ?? 1),
        limit: Number(new URL(request.url).searchParams.get('limit') ?? 50),
        legacy_local_count: 0,
      })
    }),
    storageConsistency: http.get('/api/v1/storage/consistency', ({ request }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      const adminDenied = globalAdminGuard(request)
      if (adminDenied != null) return adminDenied
      const query = new URL(request.url).searchParams
      if (query.get('_mock_error') === '1') {
        return jsonError(500, 'INTERNAL', '存储一致性检查失败（mock 错误态演示）')
      }
      const deepHash = query.get('deep_hash') === 'true'
      return HttpResponse.json(deepHash ? {
        checked_at: Date.now(),
        deep_hash: true,
        backend: 's3',
        findings: [{
          kind: 'hash_mismatch',
          resource: 'artifact',
          backend: 's3',
          key: 'demo/release/12/package/app.tgz',
          expected_size: 4096,
          actual_size: 4096,
          detail: '对象哈希校验失败',
        }],
        backlog: {
          pending_uploads: 2,
          pending_multipart_uploads: 1,
          pending_deletions: 1,
          pending_archives: 1,
        },
        errors: ['归档积压等待重试'],
      } : {
        checked_at: Date.now(),
        deep_hash: false,
        backend: 's3',
        findings: [],
        backlog: {
          pending_uploads: 0,
          pending_multipart_uploads: 0,
          pending_deletions: 0,
          pending_archives: 0,
        },
        errors: [],
      })
    }),
    s3Config: http.get('/api/v1/config/s3', ({ request }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      const adminDenied = globalAdminGuard(request)
      if (adminDenied != null) return adminDenied
      return HttpResponse.json(storageState())
    }),
    s3ConfigPut: http.put('/api/v1/config/s3', async ({ request }) => {
      const denied = guard(options, request) ?? globalAdminGuard(request)
      if (denied) return denied
      let body: unknown
      try { body = await request.json() } catch { return jsonError(422, 'VALIDATION_FAILED', '构建存储配置校验失败') }
      const candidate = storageCandidate(body, authStorage.savedStorage)
      if (!candidate) return jsonError(422, 'VALIDATION_FAILED', '构建存储配置校验失败')
      if (authStorage.effectiveStorage.build_data_backend === 's3' && (['endpoint', 'region', 'bucket', 'prefix'] as const).some(field => candidate.view.s3?.[field] !== authStorage.effectiveStorage.s3?.[field])) {
        return jsonError(409, 'CONFLICT', '当前 S3 快照仍可创建构建；请先保存本地共同后端并重启，再修改或清除 S3 身份')
      }
      const changed = JSON.stringify(candidate.view) !== JSON.stringify(authStorage.savedStorage) || candidate.credentialsChanged
      const before = authStorage.savedStorage
      authStorage.savedStorage = candidate.view
      authStorage.savedCredentialsChanged = authStorage.savedStorage.s3 != null && (authStorage.savedCredentialsChanged || candidate.credentialsChanged)
      if (changed) db.insertAudit(sessionUser(request) ?? 'admin', 'instance_settings_changed', null, { group: 'build_storage', before, after: authStorage.savedStorage, credentials_changed: candidate.credentialsChanged })
      return HttpResponse.json(storageState())
    }),
    s3TestConnection: http.post('/api/v1/config/s3/test-connection', async ({ request }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      const adminDenied = globalAdminGuard(request)
      if (adminDenied != null) return adminDenied
      const body = await request.text()
      if (body.trim()) {
        let input: unknown
        try { input = JSON.parse(body) } catch { return jsonError(422, 'VALIDATION_FAILED', '构建存储配置校验失败') }
        if (!storageCandidate(input, authStorage.savedStorage)?.view.s3) return jsonError(422, 'VALIDATION_FAILED', '构建存储配置校验失败')
      } else if (!authStorage.effectiveStorage.s3) return jsonError(409, 'CONFLICT', '未配置 S3 后端，无法测试连接')
      return HttpResponse.json({
        ok: true,
        checks: [
          { op: 'put', ok: true },
          { op: 'head', ok: true },
          { op: 'range_get', ok: true },
          { op: 'copy', ok: true },
          { op: 'multipart_upload', ok: true },
          { op: 'multipart_copy', ok: true },
          { op: 'delete', ok: true },
        ],
      })
    }),

    // ----- 日志归档状态（ADR-0027；项目 viewer 可读，状态与正文 API 分离）-----
    logArchiveStatus: http.get(
      '/api/v1/projects/:name/pipelines/:pipeline/builds/:number/jobs/:job/attempts/:attempt/logs/status',
      ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        const name = String(params.name)
        const user = sessionUser(request) ?? 'admin'
        if (db.projectRoleOf(user, name) == null) {
          return jsonError(404, 'NOT_FOUND', '项目不存在')
        }
        const pipeline = String(params.pipeline)
        const buildNumber = Number(params.number)
        const job = String(params.job)
        const attempt = Number(params.attempt)
        const detail = dynamicDetail(name, pipeline, buildNumber)
          ?? db.buildDetailOf(name, pipeline, buildNumber)
        if (detail == null) return jsonError(404, 'NOT_FOUND', '构建不存在')
        const jobExists = detail.stages.some((stage) =>
          stage.jobs.some((item) => item.name === job && item.attempt === attempt),
        )
        if (!jobExists) {
          return jsonError(404, 'NOT_FOUND', `任务 ${job}（attempt ${attempt}）不存在`)
        }
        return HttpResponse.json(
          db.archiveStatusOf(
            name,
            pipeline,
            buildNumber,
            job,
            attempt,
          ),
        )
      },
    ),

    logArchiveBacklog: http.get('/api/v1/log-archives', ({ request }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      const adminDenied = globalAdminGuard(request)
      if (adminDenied != null) return adminDenied
      const url = new URL(request.url)
      const agent = url.searchParams.get('agent')
      const offset = Number(url.searchParams.get('offset') ?? '0')
      return HttpResponse.json(db.logArchiveBacklog(agent, offset))
    }),

    logArchiveMarkLost: http.post(
      '/api/v1/log-archives/:jobId/:attempt/lost',
      async ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        const adminDenied = globalAdminGuard(request)
        if (adminDenied != null) return adminDenied
        const body = (await request.json()) as { reason?: unknown }
        const reason = typeof body.reason === 'string' ? body.reason.trim() : ''
        if (reason === '' || new TextEncoder().encode(reason).byteLength > 2000) {
          return validationError([], '必须填写丢失原因（最多 2000 字节）')
        }
        const status = db.markLogArchiveLost(
          Number(params.jobId),
          Number(params.attempt),
          reason,
          sessionUser(request) ?? 'admin',
        )
        if (status == null) {
          return jsonError(409, 'CONFLICT', '只有待归档日志可以标记永久丢失')
        }
        return HttpResponse.json(status)
      },
    ),

    // ----- Agent 清单（后端 api/agents.rs；构建机页消费）-----
    agentsList: http.get('/api/v1/agents', async ({ request }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      await delay(150)
      return HttpResponse.json(db.AGENTS)
    }),

    // ----- 构建机详情 / 编辑停用 / 工作区 / 缓存（票 #106，M1/M4 契约缺口：
    //       后端阶段照单实现；形态按 api/agents.rs 既有契约）-----
    agentDetail: http.get('/api/v1/agents/:name', async ({ request, params }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      await delay(150)
      const agent = db.AGENTS.find((a) => a.name === String(params.name))
      if (agent == null) {
        return jsonError(404, 'AGENT_NOT_FOUND', `构建机 ${String(params.name)} 不存在`)
      }
      return HttpResponse.json(agent)
    }),

    agentPatch: http.patch('/api/v1/agents/:name', async ({ request, params }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      await delay(250)
      const agent = db.AGENTS.find((a) => a.name === String(params.name))
      if (agent == null) {
        return jsonError(404, 'AGENT_NOT_FOUND', `构建机 ${String(params.name)} 不存在`)
      }
      const body = (await request.json()) as {
        disabled?: boolean
        max_concurrency?: number
        custom_labels?: string[]
      }
      if (body.disabled != null) {
        agent.disabled = body.disabled
        // 停用即踢线（ADR-0008：停用 Agent 不再参与调度，连接关闭）。
        // 重新启用不就地恢复 online——真实语义是等 Agent 进程重连心跳
        // （mock 会话内无心跳源，启用后保持离线是正确形态，非缺陷）。
        if (body.disabled) {
          agent.online = false
          agent.active_jobs = 0
        }
      }
      if (body.max_concurrency != null) agent.max_concurrency = body.max_concurrency
      if (body.custom_labels != null) agent.custom_labels = body.custom_labels
      agent.updated_at = Date.now()
      return HttpResponse.json(agent)
    }),

    // 工作区 / 缓存走通道往返（ADR-0011/0012）：离线 → 409，fire-and-forget
    // 清理/删除 → 202 空体。fixture 只给在线机器造条目（离线机器列表不可达）。
    agentWorkspaceList: http.post('/api/v1/agents/:name/workspace/list', async ({ request, params }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      await delay(300)
      const agent = db.AGENTS.find((a) => a.name === String(params.name))
      if (agent == null) {
        return jsonError(404, 'AGENT_NOT_FOUND', `构建机 ${String(params.name)} 不存在`)
      }
      if (!agent.online) {
        return jsonError(409, 'AGENT_OFFLINE', '构建机离线，无法经通道查询工作区')
      }
      return HttpResponse.json({ entries: db.workspaceEntriesOf(agent.name) })
    }),

    agentWorkspaceClean: http.post('/api/v1/agents/:name/workspace/clean', async ({ request, params }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      await delay(200)
      const agent = db.AGENTS.find((a) => a.name === String(params.name))
      if (agent == null) {
        return jsonError(404, 'AGENT_NOT_FOUND', `构建机 ${String(params.name)} 不存在`)
      }
      if (!agent.online) {
        return jsonError(409, 'AGENT_OFFLINE', '构建机离线，无法经通道下发清理指令')
      }
      return new HttpResponse(null, { status: 202 })
    }),

    agentCacheList: http.post('/api/v1/agents/:name/cache/list', async ({ request, params }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      await delay(300)
      const agent = db.AGENTS.find((a) => a.name === String(params.name))
      if (agent == null) {
        return jsonError(404, 'AGENT_NOT_FOUND', `构建机 ${String(params.name)} 不存在`)
      }
      if (!agent.online) {
        return jsonError(409, 'AGENT_OFFLINE', '构建机离线，无法经通道查询缓存')
      }
      return HttpResponse.json({ entries: db.cacheEntriesOf(agent.name) })
    }),

    agentCacheDelete: http.post('/api/v1/agents/:name/cache/delete', async ({ request, params }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      await delay(200)
      const agent = db.AGENTS.find((a) => a.name === String(params.name))
      if (agent == null) {
        return jsonError(404, 'AGENT_NOT_FOUND', `构建机 ${String(params.name)} 不存在`)
      }
      if (!agent.online) {
        return jsonError(409, 'AGENT_OFFLINE', '构建机离线，无法经通道下发删除指令')
      }
      return new HttpResponse(null, { status: 202 })
    }),

    // ----- 机密（spec #110，后端 api/secrets.rs 契约同形；项目 admin 档）-----
    // 值只写不读：PUT body 的 value 在 handler 即被丢弃（db 只记名），任何
    // 响应无值形态；写/删同步落审计（detail 只记名——audit 演示同源闭环）。
    secretsList: http.get('/api/v1/projects/:name/secrets', async ({ request, params }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      const name = String(params.name)
      await delay(150)
      if (isErrorFixture(name)) {
        return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
      }
      const user = sessionUser(request) ?? 'admin'
      const deniedAdmin = projectAdminGuard(user, name)
      if (deniedAdmin != null) return deniedAdmin
      return HttpResponse.json(db.listSecretsOf(name).map((n) => ({ name: n })))
    }),

    secretPut: http.put(
      '/api/v1/projects/:name/secrets/:secret',
      async ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        const name = String(params.name)
        const secret = String(params.secret)
        await delay(200)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        const user = sessionUser(request) ?? 'admin'
        const deniedAdmin = projectAdminGuard(user, name)
        if (deniedAdmin != null) return deniedAdmin
        // 名校验与后端同规则（非空、字母数字 + `_`）：非法 422 不落写入。
        if (!/^[A-Za-z0-9_]+$/.test(secret)) {
          return validationError([
            { path: 'secret', message: '机密名须为非空、由字母数字与下划线组成（env 键字符集）' },
          ])
        }
        const body = (await request.json()) as { value?: string }
        // 值形态只在请求体出现一次——handler 收到即弃（db 只记名）。
        void body?.value
        const existed = db.upsertSecret(name, secret)
        db.insertAudit(user, existed ? 'secret_overwritten' : 'secret_created', name, { secret })
        return new HttpResponse(null, { status: 204 })
      },
    ),

    secretDelete: http.delete(
      '/api/v1/projects/:name/secrets/:secret',
      async ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        const name = String(params.name)
        const secret = String(params.secret)
        await delay(200)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        const user = sessionUser(request) ?? 'admin'
        const deniedAdmin = projectAdminGuard(user, name)
        if (deniedAdmin != null) return deniedAdmin
        if (!db.deleteSecret(name, secret)) {
          return jsonError(404, 'NOT_FOUND', `机密不存在：${secret}`)
        }
        db.insertAudit(user, 'secret_deleted', name, { secret })
        return new HttpResponse(null, { status: 204 })
      },
    ),

    // ----- 升级包 / Agent 升级指令（spec #111；升级端点后端已交付——票 #76
    //       B5-T4/ADR-0017，此处 mock 与 api/upgrade_packages.rs、agents.rs
    //       契约同形：raw octet 上传 + X-Sisyphus-Filename 头、窗口 409、
    //       文件名非法 422、全量 issued/skipped 汇总、单台已在目标版本 409）-----
    upgradePackagesList: http.get('/api/v1/upgrade-packages', async ({ request }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      const deniedAdmin = globalAdminGuard(request)
      if (deniedAdmin != null) return deniedAdmin
      await delay(150)
      return HttpResponse.json(db.UPGRADE_PACKAGES)
    }),

    upgradePackageUpload: http.post('/api/v1/upgrade-packages', async ({ request }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      const user = sessionUser(request) ?? 'admin'
      const deniedAdmin = globalAdminGuard(request)
      if (deniedAdmin != null) return deniedAdmin
      await delay(300)
      // 包名在 X-Sisyphus-Filename 头（raw octet body 只有包字节）。
      const packageName = request.headers.get('x-sisyphus-filename')?.trim() ?? ''
      if (packageName === '') {
        return validationError([{ path: 'filename', message: '缺少 X-Sisyphus-Filename 头' }])
      }
      const bytes = await request.arrayBuffer()
      const result = db.uploadUpgradePackage(packageName, bytes.byteLength)
      if ('error' in result) {
        if (result.error === 'window') {
          return jsonError(409, 'CONFLICT', `版本窗外（须 ≥ N-1 且 ≤ Server ${db.SERVER_VERSION.major}.${db.SERVER_VERSION.minor}.${db.SERVER_VERSION.patch}）：${packageName}`)
        }
        return validationError([
          { path: 'filename', message: `文件名不可解析（ADR-0010 规范 sisyphus-agent-<ver>-<os>-<arch>）：${packageName}` },
        ])
      }
      db.insertAudit(user, 'upgrade_package_uploaded', null, { package: packageName })
      return HttpResponse.json(result.ok, { status: 201 })
    }),

    upgradePackageDelete: http.delete(
      '/api/v1/upgrade-packages/:name',
      async ({ request, params }) => {
        const denied = guard(options, request)
        if (denied != null) return denied
        const user = sessionUser(request) ?? 'admin'
        const deniedAdmin = globalAdminGuard(request)
        if (deniedAdmin != null) return deniedAdmin
        await delay(200)
        const name = String(params.name)
        if (!db.deleteUpgradePackage(name)) {
          return jsonError(404, 'NOT_FOUND', `升级包不存在：${name}`)
        }
        db.insertAudit(user, 'upgrade_package_deleted', null, { package: name })
        return new HttpResponse(null, { status: 204 })
      },
    ),

    agentsUpgradeAll: http.post('/api/v1/agents/upgrade', async ({ request }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      const user = sessionUser(request) ?? 'admin'
      const deniedAdmin = globalAdminGuard(request)
      if (deniedAdmin != null) return deniedAdmin
      await delay(300)
      const body = (await request.json()) as { package_name?: string }
      const pkgRow = db.UPGRADE_PACKAGES.find((p) => p.package_name === body.package_name)
      if (pkgRow == null) {
        return jsonError(404, 'NOT_FOUND', `升级包不存在：${body.package_name ?? ''}`)
      }
      const { issued, skipped, targets } = db.upgradeAllAgents(pkgRow)
      db.insertAudit(user, 'upgrade_command_issued', null, { package: pkgRow.package_name, agents: targets })
      return HttpResponse.json(
        { package_name: pkgRow.package_name, issued, skipped },
        { status: 202 },
      )
    }),

    agentsUpgradeOne: http.post('/api/v1/agents/:name/upgrade', async ({ request, params }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      const user = sessionUser(request) ?? 'admin'
      const deniedAdmin = globalAdminGuard(request)
      if (deniedAdmin != null) return deniedAdmin
      await delay(300)
      const name = String(params.name)
      const body = (await request.json()) as { package_name?: string }
      const pkgRow = db.UPGRADE_PACKAGES.find((p) => p.package_name === body.package_name)
      if (pkgRow == null) {
        return jsonError(404, 'NOT_FOUND', `升级包不存在：${body.package_name ?? ''}`)
      }
      const result = db.upgradeOneAgent(name, pkgRow)
      if (result == null) {
        return jsonError(404, 'AGENT_NOT_FOUND', `构建机 ${name} 不存在`)
      }
      if (result === 'already') {
        return jsonError(409, 'CONFLICT', `构建机 ${name} 已在目标版本`)
      }
      db.insertAudit(user, 'upgrade_command_issued', null, { package: pkgRow.package_name, agents: [name] })
      return HttpResponse.json(result, { status: 202 })
    }),

    // ----- 用户管理（spec #111；后端 api/users.rs 契约同形：全局 admin 专属、
    //       建号 409 重名/422 校验、禁用即踢线级联删 PAT、代办重置密码）-----
    usersList: http.get('/api/v1/users', async ({ request }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      const deniedAdmin = globalAdminGuard(request)
      if (deniedAdmin != null) return deniedAdmin
      await delay(150)
      return HttpResponse.json(db.listUsers())
    }),

    userCreate: http.post('/api/v1/users', async ({ request }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      const user = sessionUser(request) ?? 'admin'
      const deniedAdmin = globalAdminGuard(request)
      if (deniedAdmin != null) return deniedAdmin
      await delay(250)
      const body = (await request.json()) as {
        username?: string
        password?: string
        is_admin?: boolean
      }
      const username = body.username?.trim() ?? ''
      const issues: { path: string; message: string }[] = []
      if (!db.validUsername(username)) {
        issues.push({ path: 'username', message: '用户名须为 1-64 位字母数字或 _ . -' })
      }
      if ((body.password ?? '').length < 8) {
        issues.push({ path: 'password', message: '密码最小长度 8 位' })
      }
      if (issues.length > 0) return validationError(issues)
      if (db.USERS.some((u) => u.username === username)) {
        return jsonError(409, 'CONFLICT', `用户名已存在：${username}`)
      }
      const created = db.createUser(username, body.password ?? '', body.is_admin ?? false)
      db.insertAudit(user, 'user_created', null, { username })
      return HttpResponse.json(created, { status: 201 })
    }),

    userPatch: http.patch('/api/v1/users/:name', async ({ request, params }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      const actor = sessionUser(request) ?? 'admin'
      const deniedAdmin = globalAdminGuard(request)
      if (deniedAdmin != null) return deniedAdmin
      await delay(200)
      const name = String(params.name)
      const body = (await request.json()) as { disabled?: boolean }
      const updated = db.patchUser(name, body.disabled === true)
      if (updated === 'last_enabled_admin') {
        return jsonError(412, 'PRECONDITION_FAILED', '不能禁用最后一位仍启用的全局管理员')
      }
      if (updated == null) {
        return jsonError(404, 'NOT_FOUND', `用户不存在：${name}`)
      }
      db.insertAudit(actor, body.disabled ? 'user_disabled' : 'user_enabled', null, { username: name })
      return HttpResponse.json(updated)
    }),

    userResetPassword: http.put('/api/v1/users/:name/password', async ({ request, params }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      const actor = sessionUser(request) ?? 'admin'
      const deniedAdmin = globalAdminGuard(request)
      if (deniedAdmin != null) return deniedAdmin
      await delay(200)
      const name = String(params.name)
      const body = (await request.json()) as { new_password?: string }
      if ((body.new_password ?? '').length < 8) {
        return validationError([{ path: 'new_password', message: '密码最小长度 8 位' }])
      }
      if (!db.resetUserPassword(name, body.new_password ?? '')) {
        return jsonError(404, 'NOT_FOUND', `用户不存在：${name}`)
      }
      db.insertAudit(actor, 'password_reset', null, { username: name })
      return new HttpResponse(null, { status: 204 })
    }),

    // ----- PAT（spec #111；后端 api/tokens.rs 契约同形：权限 = owner 本人、
    //       值仅创建响应一次（此后任何端点不回显）、吊销 id+属主双条件 404
    //       同形、过期时间须晚于当前时间 422）-----
    tokensList: http.get('/api/v1/auth/tokens', async ({ request }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      await delay(120)
      const user = sessionUser(request) ?? 'admin'
      return HttpResponse.json(db.patsOf(user))
    }),

    tokenCreate: http.post('/api/v1/auth/tokens', async ({ request }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      const user = sessionUser(request) ?? 'admin'
      await delay(250)
      const body = (await request.json()) as { name?: string; expires_at?: number | null }
      const name = body.name?.trim() ?? ''
      const issues: { path: string; message: string }[] = []
      if (name === '') {
        issues.push({ path: 'name', message: '令牌名不能为空' })
      }
      if (body.expires_at != null && body.expires_at <= Date.now()) {
        issues.push({ path: 'expires_at', message: '过期时间须晚于当前时间' })
      }
      if (issues.length > 0) return validationError(issues)
      const row = db.addPat(user, name, body.expires_at ?? null)
      db.insertAudit(user, 'pat_created', null, { name })
      // 完整令牌仅此一次返回（db 只记行——值不落 fixture，任何端点不再回显）。
      const token = `sis_${Array.from({ length: 43 }, () => 'abcdefghijklmnopqrstuvwxyz234567'[Math.floor(Math.random() * 32)]).join('')}`
      return HttpResponse.json(
        {
          token,
          id: row.id,
          name: row.name,
          expires_at: row.expires_at,
          created_at: row.created_at,
        },
        { status: 201 },
      )
    }),

    tokenRevoke: http.delete('/api/v1/auth/tokens/:id', async ({ request, params }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      const user = sessionUser(request) ?? 'admin'
      await delay(200)
      const row = db.revokePat(user, Number(params.id))
      if (row == null) {
        return jsonError(404, 'NOT_FOUND', '令牌不存在')
      }
      db.insertAudit(user, 'pat_revoked', null, { name: row.name })
      return new HttpResponse(null, { status: 204 })
    }),


    // 参数合法性同 parse_filter/parse_paging：未知事件类型 422、limit 越界
    // 422、offset 负 422；user/project trim 后空串视为未过滤。
    auditList: http.get('/api/v1/audit', async ({ request }) => {
      const denied = guard(options, request)
      if (denied != null) return denied
      await delay(150)
      const user = sessionUser(request) ?? 'admin'
      if (!db.USERS.find((u) => u.username === user)?.is_admin) {
        return jsonError(403, 'FORBIDDEN', '非全局管理员（审计仅全局 admin 可读）')
      }
      const url = new URL(request.url)
      // 事件类型取值域校验（AuditEvent::parse 同义：未知值 422，不静默放宽）。
      const rawEvent = url.searchParams.get('event')
      if (rawEvent != null && rawEvent !== '' && !AUDIT_EVENTS.includes(rawEvent as AuditEventDto)) {
        return validationError([
          { path: 'event', message: `未知事件类型：${rawEvent}（取值域见 OpenAPI enum）` },
        ])
      }
      // 分页校验：limit 缺省 50、1..=200；offset 缺省 0、非负。非法 422。
      const parsedPage = parseOffsetPage(url)
      if (parsedPage.error) return parsedPage.error
      const { limit, offset } = parsedPage.page!
      const trim = (key: string): string | undefined => {
        const raw = url.searchParams.get(key)?.trim()
        return raw ? raw : undefined
      }
      const since = url.searchParams.get('since')
      const until = url.searchParams.get('until')
      const rows = db.queryAudit({
        since: since != null && since !== '' ? Number(since) : undefined,
        until: until != null && until !== '' ? Number(until) : undefined,
        user: trim('user'),
        project: trim('project'),
        event: rawEvent != null && rawEvent !== '' ? (rawEvent as AuditEventDto) : undefined,
        limit: Number.MAX_SAFE_INTEGER,
        offset: 0,
      })
      return HttpResponse.json(paginate(rows, { limit, offset }))
    }),
  }

  return createDomainHandlerRegistry(h).compose()
}
