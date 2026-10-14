import { http, HttpResponse, delay } from 'msw'
import type { MeResponse } from '@/api/http'
import { runtimeDefaults, validRetentionDays } from '@/api/runtimePolicy'
import type { BuildStorageView } from '@/api/types'
import type { storageCandidate } from '../buildStorage'
import type { jsonError } from '../policy'

export interface AuthAdapterState { setupReady: boolean; setupStarted: boolean; setupBackend: 'unselected' | 'sqlite' | 'postgresql'; setupFailed: boolean; setupPostgres: { host: string; port: number; database: string; username: string; password: string; tls: string; ca_path: string }; setupAuthorized: boolean; setupCompleted: boolean }
export interface AuthAdapterStorageState { effectiveStorage: BuildStorageView; savedStorage: BuildStorageView; savedCredentialsChanged: boolean }
export interface AuthAdapterContext { options: { authEnforced: boolean; demo?: boolean }; sessions: Set<string>; sessionUser: (request: Request) => string | null; jsonError: typeof jsonError; sessionCookie: string; state: AuthAdapterState; fixtures: { findUser: (username: string) => { username: string; is_admin: boolean } | undefined; activateInitialRuntimePolicy: (policy: Parameters<typeof import('../db').activateInitialRuntimePolicy>[0]) => void }; initialization: { storage: AuthAdapterStorageState; storageCandidate: typeof storageCandidate } }

export function createAuthHandlers(ctx: AuthAdapterContext) {
  const { options, sessionUser, jsonError, sessions, sessionCookie, state, fixtures, initialization } = ctx
  const { storage, storageCandidate } = initialization
  const setupValue = <T>(value: T, editable = true) => ({ value, source: 'default', editable })
  const setupConfig = () => ({
    state: state.setupReady ? 'database_ready' : state.setupFailed ? 'preparation_failed' : 'unselected',
    database: { backend: setupValue(state.setupBackend, !state.setupReady), postgres: { host: setupValue(state.setupPostgres.host, !state.setupReady), port: setupValue(state.setupPostgres.port, !state.setupReady), database: setupValue(state.setupPostgres.database, !state.setupReady), username: setupValue(state.setupPostgres.username, !state.setupReady), password: { configured: !!state.setupPostgres.password, source: 'default', editable: !state.setupReady }, tls: setupValue(state.setupPostgres.tls, !state.setupReady), ca_path: setupValue(state.setupPostgres.ca_path, !state.setupReady) } },
    config_dir: setupValue('/config', false), data_dir: setupValue('/data', false), local_artifacts: setupValue('/data/artifacts', false), master_key_path: setupValue('/data/master.key', false), retention_days: { ...setupValue(30), restart_required: false }, log_retention_days: { ...setupValue(30), restart_required: false }, build_data_backend: setupValue('local'), s3: { configured: false, endpoint: setupValue(''), region: setupValue(''), bucket: setupValue(''), prefix: setupValue(''), ca_path: setupValue(''), path_style: setupValue(true), access_key_id: { configured: false, source: 'default', editable: true }, secret_access_key: { configured: false, source: 'default', editable: true } }, restart_required: false,
  })
  return {
    setupComplete: http.post('/api/v1/auth/setup/complete', async ({ request }) => {
      if (state.setupCompleted) return jsonError(404, 'NOT_FOUND', '初始化已完成')
      if (!state.setupAuthorized) return jsonError(401, 'UNAUTHORIZED', '需要 Setup 授权')
      if (!state.setupReady) return jsonError(422, 'VALIDATION_FAILED', '请先初始化数据库')
      await delay(250)
      const body = (await request.json()) as { username?: string; password?: string; database_backend?: string; postgres?: Partial<typeof state.setupPostgres>; retention_days?: number; log_retention_days?: number; build_data_backend?: string; s3?: Record<string, unknown> }
      if (body.database_backend && body.database_backend !== state.setupBackend) return jsonError(422, 'VALIDATION_FAILED', '数据库已就绪，不能切换后端')
      if (body.postgres && Object.keys(body.postgres).some(key => body.postgres![key as keyof typeof state.setupPostgres] !== state.setupPostgres[key as keyof typeof state.setupPostgres])) {
        return jsonError(422, 'VALIDATION_FAILED', '数据库已就绪，不能切换初始化目标')
      }
      for (const field of ['retention_days', 'log_retention_days'] as const) {
        if (body[field] != null && !validRetentionDays(body[field])) return jsonError(422, 'VALIDATION_FAILED', '保留期超出有效范围')
      }
      const username = body.username?.trim() ?? ''
      if (username === '' || !body.password || body.password.length < 8) {
        return jsonError(422, 'VALIDATION_FAILED', '凭据输入校验失败')
      }
      const candidate = storageCandidate({ build_data_backend: body.build_data_backend ?? 'local', s3: body.s3 ? { prefix: '', path_style: true, ca_path: null, ...body.s3 } : null }, storage.savedStorage)
      if (!candidate) return jsonError(422, 'VALIDATION_FAILED', '构建存储配置校验失败')
      // Recheck after asynchronous parsing/delay so concurrent completions
      // still have one winner, like the real initialization transaction.
      if (state.setupCompleted) return jsonError(404, 'NOT_FOUND', '初始化已完成')
      storage.savedStorage = candidate.view
      storage.effectiveStorage = structuredClone(candidate.view)
      storage.savedCredentialsChanged = false
      state.setupAuthorized = false
      fixtures.activateInitialRuntimePolicy({ ...runtimeDefaults, retention_days: body.retention_days ?? 30, log_retention_days: body.log_retention_days ?? 30 })
      state.setupCompleted = true
      return HttpResponse.json(
        { state: 'completed', username, is_admin: true, restart_required: false },
        { status: 201 },
      )
    }),

    // ----- 首装引导 / 页面动作：建 Agent / 建项目（fixture 增量追加）-----
    login: http.post('/api/v1/auth/login', async ({ request }) => {
      await delay(300)
      const body = (await request.json()) as {
        username?: string
        password?: string
        remember_me?: boolean
      }
      // 演示便利：任意非空账号密码均可登录（仍是真实 POST 往返；空凭据
      // 走 401 失败路径）。固定演示账号见 db.USERS（admin 为管理员）。
      const username = body.username?.trim() ?? ''
      if (username === '' || !body.password) {
        return jsonError(401, 'INVALID_CREDENTIALS', '用户名或密码错误')
      }
      const user = fixtures.findUser(username) ?? {
        id: 0,
        username,
        password: '',
        is_admin: username === 'admin',
      }
      sessions.add(user.username)
      return HttpResponse.json(
        { username: user.username, is_admin: user.is_admin } satisfies MeResponse,
        {
          status: 200,
          // 注意：mock 会话 cookie 不带 HttpOnly——MSW worker 经 document.cookie
          // 落 cookie，HttpOnly 属性会被浏览器丢弃导致会话立不住。
          // remember_me（契约先行，票 #114）：勾选带 30 天 Max-Age（保持登录），
          // 否则会话级 cookie（关浏览器即失效）。
          headers: {
            'Set-Cookie': `${sessionCookie}=${encodeURIComponent(user.username)}; Path=/; SameSite=Lax${
              body.remember_me ? '; Max-Age=2592000' : ''
            }`,
          },
        },
      )
    }),

    logout: http.post('/api/v1/auth/logout', ({ request }) => {
      sessions.delete(sessionUser(request) ?? '')
      return new HttpResponse(null, {
        status: 204,
        headers: { 'Set-Cookie': `${sessionCookie}=; Path=/; SameSite=Lax; Max-Age=0` },
      })
    }),

    me: http.get('/api/v1/auth/me', ({ request }) => {
      const user = sessionUser(request)
      if (options.authEnforced && user == null) {
        return jsonError(401, 'UNAUTHORIZED', '未登录或会话已过期')
      }
      const known = fixtures.findUser(user ?? 'admin')
      return HttpResponse.json({
        username: known?.username ?? 'admin',
        is_admin: known?.is_admin ?? true,
      } satisfies MeResponse)
    }),

    // Demo fixture has an initialized instance.
    setupStatus: http.get('/api/v1/auth/setup-status', () =>
      HttpResponse.json({ setup_needed: state.setupStarted && !state.setupCompleted })),

    setupVerify: http.post('/api/v1/auth/setup/verify', async () => {
      if (state.setupCompleted) return jsonError(404, 'NOT_FOUND', '初始化已完成')
      state.setupAuthorized = true
      state.setupStarted = true
      return new HttpResponse(null, { status: 204 })
    }),
    setupConfig: http.get('/api/v1/auth/setup/config', () => state.setupCompleted
      ? jsonError(404, 'NOT_FOUND', '初始化已完成') : !state.setupAuthorized
        ? jsonError(401, 'UNAUTHORIZED', '需要 Setup 授权') : HttpResponse.json(setupConfig())),
    setupDatabase: http.post('/api/v1/auth/setup/database', async ({ request }) => {
      if (state.setupCompleted) return jsonError(404, 'NOT_FOUND', '初始化已完成')
      if (!state.setupAuthorized) return jsonError(401, 'UNAUTHORIZED', '需要 Setup 授权')
      const body = await request.json() as { database_backend?: string; postgres?: Partial<typeof state.setupPostgres>; build_data_backend?: string; s3?: Record<string, unknown> }
      if (body.database_backend !== 'sqlite' && body.database_backend !== 'postgresql') return jsonError(422, 'VALIDATION_FAILED', '请选择数据库')
      if (state.setupReady && state.setupBackend !== body.database_backend) return jsonError(422, 'VALIDATION_FAILED', '数据库已就绪，不能切换后端')
      if (body.database_backend === 'postgresql') {
        const candidate = { ...state.setupPostgres, ...body.postgres }
        if (state.setupReady && Object.keys(candidate).some(key => candidate[key as keyof typeof candidate] !== state.setupPostgres[key as keyof typeof candidate])) {
          return jsonError(422, 'VALIDATION_FAILED', '数据库已就绪，不能切换初始化目标')
        }
        if (!candidate.host.trim() || !candidate.database.trim() || !candidate.username.trim() || !candidate.password.trim() ||
            !Number.isInteger(candidate.port) || candidate.port < 1 || candidate.port > 65535 || !['verify-full', 'disable'].includes(candidate.tls)) {
          state.setupFailed = true
          return jsonError(422, 'VALIDATION_FAILED', 'PostgreSQL 连接参数无效')
        }
        state.setupPostgres = candidate
      }
      state.setupBackend = body.database_backend
      state.setupReady = true
      state.setupFailed = false
      return HttpResponse.json(setupConfig())
    }),
  }
}
