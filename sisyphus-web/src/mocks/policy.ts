import { HttpResponse } from 'msw'

export interface ValidationIssue {
  path: string
  message: string
}

/** Shared error response policy used by every mock adapter. */
export function jsonError(status: number, code: string, message: string) {
  return HttpResponse.json({ code, message, detail: null }, { status })
}

/** Serialize validation issues to the REST contract shape. */
export function validationError(
  errors: ValidationIssue[],
  message = '项目输入校验失败',
) {
  const items = errors.map(({ path, message: issueMessage }) => ({
    path,
    message: issueMessage,
  }))
  return HttpResponse.json(
    { code: 'VALIDATION_FAILED', message, detail: { errors: items } },
    { status: 422 },
  )
}

/** SCM validation uses the same issue serializer with a dedicated message. */
export function scmValidationError(errors: ValidationIssue[]) {
  return validationError(errors, 'SCM 探测输入校验失败')
}

export interface MockPolicyDeps {
  sessionCookie: string
  isGlobalAdmin: (user: string) => boolean
  projectExists: (name: string) => boolean
  projectRoleOf: (user: string, name: string) => string | null
}

/**
 * Shared authentication and authorization policy for mock adapters.
 *
 * The policy owns only request/response decisions. Fixture access remains in
 * domain fixture modules, so adapters cannot accidentally become a second application seam.
 */
export function createMockPolicy(deps: MockPolicyDeps) {
  const sessionUser = (request: Request): string | null => {
    const sources: string[] = []
    if (typeof document !== 'undefined') sources.push(document.cookie)
    sources.push(request.headers.get('cookie') ?? '')
    for (const raw of sources) {
      const match = raw
        .split(';')
        .map((cookie) => cookie.trim())
        .find((cookie) => cookie.startsWith(`${deps.sessionCookie}=`))
      if (match) {
        return decodeURIComponent(match.slice(deps.sessionCookie.length + 1))
      }
    }
    return request.headers.get('x-sisyphus-mock-user')
  }

  const guard = (authEnforced: boolean, request: Request) => {
    if (!authEnforced || sessionUser(request) != null) return null
    return jsonError(401, 'UNAUTHORIZED', '未登录或会话已过期')
  }

  const projectAdminGuard = (user: string, name: string) => {
    if (!deps.projectExists(name)) return jsonError(404, 'NOT_FOUND', '项目不存在')
    const role = deps.projectRoleOf(user, name)
    if (role == null) return jsonError(404, 'NOT_FOUND', '项目不存在')
    if (role !== 'admin') return jsonError(403, 'FORBIDDEN', '项目权限不足')
    return null
  }

  const globalAdminGuard = (request: Request) => {
    const user = sessionUser(request) ?? 'admin'
    if (deps.isGlobalAdmin(user)) return null
    return jsonError(403, 'FORBIDDEN', '非全局管理员')
  }

  return { sessionUser, guard, projectAdminGuard, globalAdminGuard }
}

export interface OffsetPage {
  limit: number
  offset: number
}

export interface NumberedPage {
  page: number
  limit: number
}

/** Parse and validate the shared page/limit pagination contract. */
export function parsePage(
  url: URL,
  defaults: NumberedPage = { page: 1, limit: 50 },
  maximum = 100,
): { page?: NumberedPage; error?: ReturnType<typeof validationError> } {
  const rawPage = url.searchParams.get('page')
  const rawLimit = url.searchParams.get('limit')
  const page = rawPage == null || rawPage === '' ? defaults.page : Number(rawPage)
  const limit = rawLimit == null || rawLimit === '' ? defaults.limit : Number(rawLimit)
  const issues: ValidationIssue[] = []
  if (!Number.isFinite(page) || !Number.isInteger(page) || page < 1) issues.push({ path: 'page', message: 'page 须为正整数' })
  if (!Number.isFinite(limit) || !Number.isInteger(limit) || limit < 1 || limit > maximum) issues.push({ path: 'limit', message: `limit 须在 1..=${maximum} 之间` })
  if (issues.length > 0) return { error: validationError(issues) }
  return { page: { page, limit } }
}

/** Parse and validate the shared offset pagination contract. */
export function parseOffsetPage(
  url: URL,
  defaults: OffsetPage = { limit: 50, offset: 0 },
  maximum = 200,
): { page?: OffsetPage; error?: ReturnType<typeof validationError> } {
  const rawLimit = url.searchParams.get('limit')
  const rawOffset = url.searchParams.get('offset')
  const limit = rawLimit == null || rawLimit === '' ? defaults.limit : Number(rawLimit)
  const offset = rawOffset == null || rawOffset === '' ? defaults.offset : Number(rawOffset)
  const issues: ValidationIssue[] = []
  if (!Number.isFinite(limit) || !Number.isInteger(limit) || limit < 1 || limit > maximum) {
    issues.push({ path: 'limit', message: `limit 须在 1..=${maximum} 之间` })
  }
  if (!Number.isFinite(offset) || !Number.isInteger(offset) || offset < 0) {
    issues.push({ path: 'offset', message: 'offset 不能为负' })
  }
  if (issues.length > 0) return { error: validationError(issues) }
  return { page: { limit, offset } }
}

/** Stable descending timestamp ordering with deterministic tie breakers. */
export function stableSortByUpdatedAt<T extends { updated_at: number }>(
  values: readonly T[],
  tieBreakers: readonly ((left: T, right: T) => number)[] = [],
): T[] {
  return [...values].sort((left, right) => {
    const byTime = right.updated_at - left.updated_at
    if (byTime !== 0) return byTime
    for (const tieBreaker of tieBreakers) {
      const result = tieBreaker(left, right)
      if (result !== 0) return result
    }
    return 0
  })
}

/** Stable sort for list contracts whose domain-specific key is not a timestamp. */
export function stableSort<T>(values: readonly T[], compare: (left: T, right: T) => number): T[] {
  return values
    .map((value, index) => ({ value, index }))
    .sort((left, right) => compare(left.value, right.value) || left.index - right.index)
    .map(({ value }) => value)
}

export function paginate<T>(values: readonly T[], page: OffsetPage): T[] {
  return values.slice(page.offset, page.offset + page.limit)
}

/** Apply the page/limit response shape used by list endpoints. */
export function paginatePage<T>(values: readonly T[], page: number, limit: number): T[] {
  return values.slice((page - 1) * limit, page * limit)
}
