import { http, HttpResponse, delay } from 'msw'
import { AUDIT_EVENTS, type AgentResponse, type AuditEventDto, type UpgradePackageResponse, type UserResponse } from '@/api/types'
import { jsonError, paginate, parseOffsetPage, validationError } from '../policy'

export interface AdminFixtures {
  hasUser: (username: string) => boolean
  listUsers: () => readonly UserResponse[]
  validUsername: (name: string) => boolean
  createUser: (username: string, password: string, isAdmin: boolean) => UserResponse
  patchUser: (name: string, disabled: boolean) => UserResponse | 'last_enabled_admin' | null
  resetUserPassword: (name: string, password: string) => boolean
  patsOf: (user: string) => readonly { id: number; name: string; expires_at: number | null; created_at: number }[]
  addPat: (user: string, name: string, expiresAt: number | null) => { id: number; name: string; expires_at: number | null; created_at: number }
  revokePat: (user: string, id: number) => { id: number; name: string; expires_at: number | null; created_at: number } | null
  uploadUpgradePackage: (name: string, size: number) => { ok: UpgradePackageResponse } | { error: 'name_invalid' | 'window' }
  deleteUpgradePackage: (name: string) => boolean
  upgradeAllAgents: (pkg: UpgradePackageResponse) => { issued: number; skipped: number; targets: string[] }
  upgradeOneAgent: (name: string, pkg: UpgradePackageResponse) => AgentResponse | 'already' | null
  listUpgradePackages: () => readonly UpgradePackageResponse[]
  findUpgradePackage: (name: string) => UpgradePackageResponse | undefined
  insertAudit: (actor: string, event: AuditEventDto, project: string | null, detail: Record<string, unknown> | null) => void
  queryAudit: (filter: { since?: number; until?: number; user?: string; project?: string; event?: AuditEventDto; limit: number; offset: number }) => readonly unknown[]
  isGlobalAdmin: (username: string) => boolean
  serverVersion: { major: number; minor: number; patch: number }
}

export interface AdminAdapterContext {
  fixtures: AdminFixtures
  guard: (request: Request) => ReturnType<typeof jsonError> | null
  globalAdminGuard: (request: Request) => ReturnType<typeof jsonError> | null
  sessionUser: (request: Request) => string | null
}

/** 全局管理契约：用户、PAT、升级包、升级指令和审计。 */
export function createAdminHandlers(ctx: AdminAdapterContext) {
  const { fixtures, guard, globalAdminGuard, sessionUser } = ctx
  return {
    upgradePackagesList: http.get('/api/v1/upgrade-packages', async ({ request }) => {
      const denied = guard(request) ?? globalAdminGuard(request)
      if (denied != null) return denied
      await delay(150)
      return HttpResponse.json(fixtures.listUpgradePackages())
    }),

    upgradePackageUpload: http.post('/api/v1/upgrade-packages', async ({ request }) => {
      const denied = guard(request) ?? globalAdminGuard(request)
      if (denied != null) return denied
      const actor = sessionUser(request) ?? 'admin'
      await delay(300)
      const packageName = request.headers.get('x-sisyphus-filename')?.trim() ?? ''
      if (packageName === '') return validationError([{ path: 'filename', message: '缺少 X-Sisyphus-Filename 头' }])
      const result = fixtures.uploadUpgradePackage(packageName, (await request.arrayBuffer()).byteLength)
      if ('error' in result) {
        if (result.error === 'window') {
          const version = fixtures.serverVersion
          return jsonError(409, 'CONFLICT', `版本窗外（须 ≥ N-1 且 ≤ Server ${version.major}.${version.minor}.${version.patch}）：${packageName}`)
        }
        return validationError([{ path: 'filename', message: `文件名不可解析（ADR-0010 规范 sisyphus-agent-<ver>-<os>-<arch>）：${packageName}` }])
      }
      fixtures.insertAudit(actor, 'upgrade_package_uploaded', null, { package: packageName })
      return HttpResponse.json(result.ok, { status: 201 })
    }),

    upgradePackageDelete: http.delete('/api/v1/upgrade-packages/:name', async ({ request, params }) => {
      const denied = guard(request) ?? globalAdminGuard(request)
      if (denied != null) return denied
      const actor = sessionUser(request) ?? 'admin'
      await delay(200)
      const name = String(params.name)
      if (!fixtures.deleteUpgradePackage(name)) return jsonError(404, 'NOT_FOUND', `升级包不存在：${name}`)
      fixtures.insertAudit(actor, 'upgrade_package_deleted', null, { package: name })
      return new HttpResponse(null, { status: 204 })
    }),

    agentsUpgradeAll: http.post('/api/v1/agents/upgrade', async ({ request }) => {
      const denied = guard(request) ?? globalAdminGuard(request)
      if (denied != null) return denied
      const actor = sessionUser(request) ?? 'admin'
      await delay(300)
      const body = (await request.json()) as { package_name?: string }
      const pkg = fixtures.findUpgradePackage(body.package_name ?? '')
      if (pkg == null) return jsonError(404, 'NOT_FOUND', `升级包不存在：${body.package_name ?? ''}`)
      const { issued, skipped, targets } = fixtures.upgradeAllAgents(pkg)
      fixtures.insertAudit(actor, 'upgrade_command_issued', null, { package: pkg.package_name, agents: targets })
      return HttpResponse.json({ package_name: pkg.package_name, issued, skipped }, { status: 202 })
    }),

    agentsUpgradeOne: http.post('/api/v1/agents/:name/upgrade', async ({ request, params }) => {
      const denied = guard(request) ?? globalAdminGuard(request)
      if (denied != null) return denied
      const actor = sessionUser(request) ?? 'admin'
      await delay(300)
      const name = String(params.name)
      const body = (await request.json()) as { package_name?: string }
      const pkg = fixtures.findUpgradePackage(body.package_name ?? '')
      if (pkg == null) return jsonError(404, 'NOT_FOUND', `升级包不存在：${body.package_name ?? ''}`)
      const result = fixtures.upgradeOneAgent(name, pkg)
      if (result == null) return jsonError(404, 'AGENT_NOT_FOUND', `构建机 ${name} 不存在`)
      if (result === 'already') return jsonError(409, 'CONFLICT', `构建机 ${name} 已在目标版本`)
      fixtures.insertAudit(actor, 'upgrade_command_issued', null, { package: pkg.package_name, agents: [name] })
      return HttpResponse.json(result, { status: 202 })
    }),

    usersList: http.get('/api/v1/users', async ({ request }) => {
      const denied = guard(request) ?? globalAdminGuard(request)
      if (denied != null) return denied
      await delay(150)
      return HttpResponse.json(fixtures.listUsers())
    }),

    userCreate: http.post('/api/v1/users', async ({ request }) => {
      const denied = guard(request) ?? globalAdminGuard(request)
      if (denied != null) return denied
      const actor = sessionUser(request) ?? 'admin'
      await delay(250)
      const body = (await request.json()) as { username?: string; password?: string; is_admin?: boolean }
      const username = body.username?.trim() ?? ''
      const issues: { path: string; message: string }[] = []
      if (!fixtures.validUsername(username)) issues.push({ path: 'username', message: '用户名须为 1-64 位字母数字或 _ . -' })
      if ((body.password ?? '').length < 8) issues.push({ path: 'password', message: '密码最小长度 8 位' })
      if (issues.length > 0) return validationError(issues)
      if (fixtures.hasUser(username)) return jsonError(409, 'CONFLICT', `用户名已存在：${username}`)
      const created = fixtures.createUser(username, body.password ?? '', body.is_admin ?? false)
      fixtures.insertAudit(actor, 'user_created', null, { username })
      return HttpResponse.json(created, { status: 201 })
    }),

    userPatch: http.patch('/api/v1/users/:name', async ({ request, params }) => {
      const denied = guard(request) ?? globalAdminGuard(request)
      if (denied != null) return denied
      const actor = sessionUser(request) ?? 'admin'
      await delay(200)
      const name = String(params.name)
      const body = (await request.json()) as { disabled?: boolean }
      const updated = fixtures.patchUser(name, body.disabled === true)
      if (updated === 'last_enabled_admin') return jsonError(412, 'PRECONDITION_FAILED', '不能禁用最后一位仍启用的全局管理员')
      if (updated == null) return jsonError(404, 'NOT_FOUND', `用户不存在：${name}`)
      fixtures.insertAudit(actor, body.disabled ? 'user_disabled' : 'user_enabled', null, { username: name })
      return HttpResponse.json(updated)
    }),

    userResetPassword: http.put('/api/v1/users/:name/password', async ({ request, params }) => {
      const denied = guard(request) ?? globalAdminGuard(request)
      if (denied != null) return denied
      const actor = sessionUser(request) ?? 'admin'
      await delay(200)
      const name = String(params.name)
      const body = (await request.json()) as { new_password?: string }
      if ((body.new_password ?? '').length < 8) return validationError([{ path: 'new_password', message: '密码最小长度 8 位' }])
      if (!fixtures.resetUserPassword(name, body.new_password ?? '')) return jsonError(404, 'NOT_FOUND', `用户不存在：${name}`)
      fixtures.insertAudit(actor, 'password_reset', null, { username: name })
      return new HttpResponse(null, { status: 204 })
    }),

    tokensList: http.get('/api/v1/auth/tokens', async ({ request }) => {
      const denied = guard(request)
      if (denied != null) return denied
      await delay(120)
      return HttpResponse.json(fixtures.patsOf(sessionUser(request) ?? 'admin'))
    }),

    tokenCreate: http.post('/api/v1/auth/tokens', async ({ request }) => {
      const denied = guard(request)
      if (denied != null) return denied
      const actor = sessionUser(request) ?? 'admin'
      await delay(250)
      const body = (await request.json()) as { name?: string; expires_at?: number | null }
      const name = body.name?.trim() ?? ''
      const issues: { path: string; message: string }[] = []
      if (name === '') issues.push({ path: 'name', message: '令牌名不能为空' })
      if (body.expires_at != null && body.expires_at <= Date.now()) issues.push({ path: 'expires_at', message: '过期时间须晚于当前时间' })
      if (issues.length > 0) return validationError(issues)
      const row = fixtures.addPat(actor, name, body.expires_at ?? null)
      fixtures.insertAudit(actor, 'pat_created', null, { name })
      const alphabet = 'abcdefghijklmnopqrstuvwxyz234567'
      const token = `sis_${Array.from({ length: 43 }, () => alphabet[Math.floor(Math.random() * alphabet.length)]).join('')}`
      return HttpResponse.json({ token, id: row.id, name: row.name, expires_at: row.expires_at, created_at: row.created_at }, { status: 201 })
    }),

    tokenRevoke: http.delete('/api/v1/auth/tokens/:id', async ({ request, params }) => {
      const denied = guard(request)
      if (denied != null) return denied
      const actor = sessionUser(request) ?? 'admin'
      await delay(200)
      const row = fixtures.revokePat(actor, Number(params.id))
      if (row == null) return jsonError(404, 'NOT_FOUND', '令牌不存在')
      fixtures.insertAudit(actor, 'pat_revoked', null, { name: row.name })
      return new HttpResponse(null, { status: 204 })
    }),

    auditList: http.get('/api/v1/audit', async ({ request }) => {
      const denied = guard(request)
      if (denied != null) return denied
      await delay(150)
      const actor = sessionUser(request) ?? 'admin'
      if (!fixtures.isGlobalAdmin(actor)) return jsonError(403, 'FORBIDDEN', '非全局管理员（审计仅全局 admin 可读）')
      const url = new URL(request.url)
      const rawEvent = url.searchParams.get('event')
      if (rawEvent != null && rawEvent !== '' && !AUDIT_EVENTS.includes(rawEvent as AuditEventDto)) {
        return validationError([{ path: 'event', message: `未知事件类型：${rawEvent}（取值域见 OpenAPI enum）` }])
      }
      const parsedPage = parseOffsetPage(url)
      if (parsedPage.error) return parsedPage.error
      const { limit, offset } = parsedPage.page!
      const trim = (key: string): string | undefined => {
        const raw = url.searchParams.get(key)?.trim()
        return raw ? raw : undefined
      }
      const since = url.searchParams.get('since')
      const until = url.searchParams.get('until')
      const rows = fixtures.queryAudit({
        since: since != null && since !== '' ? Number(since) : undefined,
        until: until != null && until !== '' ? Number(until) : undefined,
        user: trim('user'),
        project: trim('project'),
        event: rawEvent != null && rawEvent !== '' ? rawEvent as AuditEventDto : undefined,
        limit: Number.MAX_SAFE_INTEGER,
        offset: 0,
      })
      return HttpResponse.json(paginate(rows, { limit, offset }))
    }),
  }
}
