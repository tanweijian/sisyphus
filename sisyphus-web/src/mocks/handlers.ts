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

import type {
  MemberAssignment,
  ProjectResponse,
  UpdateProjectRequest,
} from '@/api/types'
import * as db from './db'
import { storageCandidate } from './buildStorage'
import {
  createMockPolicy,
  jsonError,
  validationError,
} from './policy'
import { createDomainHandlerRegistry } from './registry'
import { createAuthHandlers } from './adapters/auth'
import { createProjectHandlers } from './adapters/projects'
import { createAgentHandlers } from './adapters/agents'
import { createAdminHandlers } from './adapters/admin'
import { createArtifactHandlers, createBuildStorageState } from './adapters/artifacts'
import { allDynamicSummaries } from './engine'
import { mergedSummaries, mergedBuildDetail, mergedBuildArtifacts } from './buildComposition'
import { createPipelineBuildHandlers, type PipelineBuildFixtures } from './adapters/pipelineBuilds'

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

const agentFixtures = {
  listAgents: () => db.AGENTS,
  findAgent: (name: string) => db.AGENTS.find((agent) => agent.name === name),
  appendAgent: (agent: import('@/api/types').AgentResponse) => { db.AGENTS.push(agent) },
  workspaceEntriesOf: (name: string) => db.workspaceEntriesOf(name),
  cacheEntriesOf: (name: string) => db.cacheEntriesOf(name),
}

const adminFixtures = {
  hasUser: (username: string) => db.USERS.some((user) => user.username === username),
  listUsers: () => db.listUsers(),
  validUsername: (name: string) => db.validUsername(name),
  createUser: (username: string, password: string, isAdmin: boolean) => db.createUser(username, password, isAdmin),
  patchUser: (name: string, disabled: boolean) => db.patchUser(name, disabled),
  resetUserPassword: (name: string, password: string) => db.resetUserPassword(name, password),
  patsOf: (user: string) => db.patsOf(user),
  addPat: (user: string, name: string, expiresAt: number | null) => db.addPat(user, name, expiresAt),
  revokePat: (user: string, id: number) => db.revokePat(user, id),
  uploadUpgradePackage: (name: string, size: number) => db.uploadUpgradePackage(name, size),
  deleteUpgradePackage: (name: string) => db.deleteUpgradePackage(name),
  upgradeAllAgents: (pkg: import('@/api/types').UpgradePackageResponse) => db.upgradeAllAgents(pkg),
  upgradeOneAgent: (name: string, pkg: import('@/api/types').UpgradePackageResponse) => db.upgradeOneAgent(name, pkg),
  listUpgradePackages: () => db.UPGRADE_PACKAGES,
  findUpgradePackage: (name: string) => db.UPGRADE_PACKAGES.find((pkg) => pkg.package_name === name),
  insertAudit: (actor: string, event: import('@/api/types').AuditEventDto, project: string | null, detail: Record<string, unknown> | null) => db.insertAudit(actor, event, project, detail),
  queryAudit: (filter: Parameters<typeof db.queryAudit>[0]) => db.queryAudit(filter),
  isGlobalAdmin: (username: string) => db.isGlobalAdmin(username),
  serverVersion: db.SERVER_VERSION,
}

const artifactFixtures = {
  demoS3Backend: db.DEMO_S3_BACKEND,
  projectId: (name: string) => db.PROJECTS.find((project) => project.name === name)?.id ?? 0,
  projectRoleOf: (user: string, name: string) => db.projectRoleOf(user, name),
  buildSummaryAt: (project: string, pipeline: string, number: number) => db.buildSummaryAt(project, pipeline, number),
  artifactSetsOf: (project: string, pipeline: string, number: number) => db.artifactSetsOf(project, pipeline, number),
  artifactSetOf: (project: string, pipeline: string, number: number, setId: number) => db.artifactSetOf(project, pipeline, number, setId),
  deleteArtifactSet: (project: string, pipeline: string, number: number, setId: number) => db.deleteArtifactSet(project, pipeline, number, setId),
  artifactDeletionJobsOf: (project: string) => db.artifactDeletionJobsOf(project),
  retryArtifactDeletion: (project: string, id: number) => db.retryArtifactDeletion(project, id),
  insertAudit: (actor: string, event: import('@/api/types').AuditEventDto, project: string | null, detail: Record<string, unknown> | null) => db.insertAudit(actor, event, project, detail),
  archiveStatusOf: (project: string, pipeline: string, number: number, job: string, attempt: number) => db.archiveStatusOf(project, pipeline, number, job, attempt),
  logArchiveBacklog: (agent: string | null, offset: number) => db.logArchiveBacklog(agent, offset),
  markLogArchiveLost: (jobId: number, attempt: number, reason: string, actor: string) => db.markLogArchiveLost(jobId, attempt, reason, actor),
}

const pipelineBuildFixtures: PipelineBuildFixtures = {
  favoritesOf: db.favoritesOf,
  favoriteResponse: db.favoriteResponse,
  latestBuildOf: db.latestBuildOf,
  addFavorite: db.addFavorite,
  removeFavorite: db.removeFavorite,
  projectRoleOf: db.projectRoleOf,
  getPipelineDefinition: db.getPipelineDefinition,
  savePipelineDefinition: db.savePipelineDefinition,
  pipelineListItemsFor: db.pipelineListItemsFor,
  findPipeline: db.findPipeline,
  STATS_WINDOW_DEFAULT: db.STATS_WINDOW_DEFAULT,
  pipelineStatsFrom: db.pipelineStatsFrom,
  cancelFixtureBuild: db.cancelFixtureBuild,
  buildSummaryAt: db.buildSummaryAt,
  deleteBuildRecord: db.deleteBuildRecord,
  projectExists: (project) => db.PROJECTS.some((item) => item.name === project),
}

export function createHandlers(options: MockHandlerOptions) {
  const authStorage = createBuildStorageState(options, artifactFixtures.demoS3Backend)
  const authState = { setupReady: false, setupStarted: false, setupBackend: 'unselected' as 'unselected' | 'sqlite' | 'postgresql', setupFailed: false, setupPostgres: { host: '', port: 5432, database: '', username: '', password: '', tls: 'verify-full', ca_path: '' }, setupAuthorized: false, setupCompleted: false }
  const h = {
    ...createAuthHandlers({ options, sessions, sessionUser, jsonError, sessionCookie: SESSION_COOKIE, state: authState, fixtures: authFixtures, initialization: { storage: authStorage, storageCandidate } }),
    ...createProjectHandlers({ fixtures: projectFixtures, sessionUser, guard: (request) => guard(options, request), jsonError, validationError, globalAdminGuard, projectAdminGuard, isErrorFixture, mergedSummaries }),
    ...createAgentHandlers({ fixtures: agentFixtures, guard: (request) => guard(options, request) }),
    ...createAdminHandlers({ fixtures: adminFixtures, guard: (request) => guard(options, request), globalAdminGuard, sessionUser }),
    ...createArtifactHandlers({ options, fixtures: artifactFixtures, storage: authStorage, guard: (request) => guard(options, request), globalAdminGuard, projectAdminGuard, sessionUser, isErrorFixture, storageCandidate, buildDetail: mergedBuildDetail, buildArtifacts: mergedBuildArtifacts }),
    ...createPipelineBuildHandlers({ fixtures: pipelineBuildFixtures, guard: (request) => guard(options, request), sessionUser, projectAdminGuard, isErrorFixture }),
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
  }

  return createDomainHandlerRegistry(h, {
    favoritesList: 'pipelines',
    favoriteAdd: 'pipelines',
    favoriteRemove: 'pipelines',
    pipelineDefinition: 'pipelines',
    pipelineDefinitionSave: 'pipelines',
    pipelinesList: 'pipelines',
    pipelineStats: 'pipelines',
    projectBuildList: 'builds',
    buildList: 'builds',
    buildDetail: 'builds',
    trigger: 'builds',
    cancel: 'builds',
    rerun: 'builds',
    removeBuild: 'builds',
    agentCreate: 'agents',
    agentsList: 'agents',
    agentDetail: 'agents',
    agentPatch: 'agents',
    agentWorkspaceList: 'agents',
    agentWorkspaceClean: 'agents',
    agentCacheList: 'agents',
    agentCacheDelete: 'agents',
    upgradePackagesList: 'upgrades',
    upgradePackageUpload: 'upgrades',
    upgradePackageDelete: 'upgrades',
    agentsUpgradeAll: 'upgrades',
    agentsUpgradeOne: 'upgrades',
    usersList: 'users',
    userCreate: 'users',
    userPatch: 'users',
    userResetPassword: 'users',
    tokensList: 'auth',
    tokenCreate: 'auth',
    tokenRevoke: 'auth',
    auditList: 'audit',
    artifactSets: 'artifacts',
    artifactSetDelete: 'artifacts',
    artifactSetFile: 'artifacts',
    artifacts: 'artifacts',
    artifactDownload: 'artifacts',
    artifactDeletions: 'artifacts',
    artifactDeletionRetry: 'artifacts',
    artifactRepository: 'artifacts',
    artifactRepositoryItems: 'artifacts',
    storageConsistency: 'artifacts',
    s3Config: 'artifacts',
    s3ConfigPut: 'artifacts',
    s3TestConnection: 'artifacts',
    logArchiveStatus: 'artifacts',
    logArchiveBacklog: 'artifacts',
    logArchiveMarkLost: 'artifacts',
  }).compose()
}
