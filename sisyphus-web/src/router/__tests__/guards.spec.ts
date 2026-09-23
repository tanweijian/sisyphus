// 路由守卫行为测试（ADR-0014/0010，票 B4-T1 骨架 + B4-T2 空库判定）：
// - 会话恢复锚点：状态未知时经 `/auth/me`（restore）恢复
// - 未认证访问受保护页 → 登录页 + redirect 回跳参数
// - 未初始化 → 受保护页先去 /setup 引导（不弹登录）
// - 已登录访问 login/setup → 回首页
// - 公开路由放行、已认证访问受保护页放行
// 只测外部行为（导航返回值），不经真实浏览器路由。

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import type { RouteLocationNormalized } from 'vue-router'

import { sessionGuard } from '@/router/guards'
import { useAuthStore } from '@/stores/auth'

/** 构造最小 RouteLocation 壳（守卫只消费 meta/name/fullPath）。 */
function route(overrides: Partial<RouteLocationNormalized> = {}): RouteLocationNormalized {
  return {
    path: '/',
    fullPath: '/',
    name: undefined,
    meta: {},
    matched: [],
    hash: '',
    query: {},
    params: {},
    redirectedFrom: undefined,
    ...overrides,
  } as unknown as RouteLocationNormalized
}

describe('sessionGuard', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    // 守卫内部经 auth.restore() 调 /auth/me（真实 fetch）——测试里 mock。
    globalThis.fetch = vi.fn()
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('状态未知时先经 /auth/me 恢复（会话恢复锚点）', async () => {
    const auth = useAuthStore()
    expect(auth.status).toBe('unknown')

    // /auth/me 返回 200（已登录）。
    globalThis.fetch = vi.fn().mockResolvedValue(
      new Response(JSON.stringify({ username: 'alice', is_admin: true }), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      }),
    )

    const result = await sessionGuard(route({ name: 'overview', meta: {} }))
    expect(result).toBe(true)
    expect(auth.isAuthed).toBe(true)
  })

  it('未认证访问受保护页 → 重定向登录 + redirect 回跳参数', async () => {
    const auth = useAuthStore()
    auth.status = 'guest'
    auth.user = null
    // 已初始化：只读状态接口返回 false → 登录页。
    globalThis.fetch = vi.fn().mockResolvedValue(
      new Response(JSON.stringify({ setup_needed: false }), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      }),
    )

    const to = route({ name: 'build-detail', fullPath: '/projects/a/pipelines/p/builds/42', meta: {} })
    const result = await sessionGuard(to)
    expect(result).toEqual({
      name: 'login',
      query: { redirect: '/projects/a/pipelines/p/builds/42' },
    })
  })

  it('新库（GET /auth/setup-status true）→ 受保护页先去 /setup 引导', async () => {
    const auth = useAuthStore()
    auth.status = 'guest'
    auth.user = null
    // 持久状态需要引导 → 去 /setup。
    globalThis.fetch = vi.fn().mockResolvedValue(
      new Response(
        JSON.stringify({ setup_needed: true }),
        {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        },
      ),
    )

    const result = await sessionGuard(route({ name: 'projects', fullPath: '/projects', meta: {} }))
    expect(result).toEqual({ name: 'setup' })
    // 探测结果缓存：随后同一 store 不重复探测。
    await sessionGuard(route({ name: 'agents', fullPath: '/agents', meta: {} }))
    expect(globalThis.fetch).toHaveBeenCalledTimes(1)
  })

  it('空库判定失败（网络）→ 回落登录（非空库语义）', async () => {
    const auth = useAuthStore()
    auth.status = 'guest'
    auth.user = null
    globalThis.fetch = vi.fn().mockRejectedValue(new TypeError('Failed to fetch'))

    const result = await sessionGuard(route({ name: 'projects', fullPath: '/projects', meta: {} }))
    expect(result).toEqual({ name: 'login', query: { redirect: '/projects' } })
  })

  it('server 不可达（unreachable）访问受保护页 → 放行（不弹登录，网络面非认证面）', async () => {
    const auth = useAuthStore()
    auth.status = 'unreachable'
    auth.user = null

    const to = route({ name: 'projects', fullPath: '/projects', meta: {} })
    const result = await sessionGuard(to)
    expect(result).toBe(true)
  })

  it('已登录访问受保护页 → 放行', async () => {
    const auth = useAuthStore()
    auth.status = 'authed'
    auth.user = { username: 'alice', isAdmin: false }

    const result = await sessionGuard(route({ name: 'projects', meta: {} }))
    expect(result).toBe(true)
  })

  it('已登录访问 login/setup → 回首页（认证面不留空屏）', async () => {
    const auth = useAuthStore()
    auth.status = 'authed'
    auth.user = { username: 'alice', isAdmin: false }

    const loginResult = await sessionGuard(route({ name: 'login', meta: { public: true } }))
    expect(loginResult).toEqual({ name: 'overview' })

    const setupResult = await sessionGuard(route({ name: 'setup', meta: { public: true } }))
    expect(setupResult).toEqual({ name: 'overview' })
  })

  it('非全局 admin 直访管理区 /admin/* → 回首页（is_admin 门控兜底）', async () => {
    const auth = useAuthStore()
    auth.status = 'authed'
    auth.user = { username: 'bob', isAdmin: false }

    const to = route({ name: 'admin-secrets', fullPath: '/admin/secrets', meta: { admin: true } })
    const result = await sessionGuard(to)
    expect(result).toEqual({ name: 'overview' })
  })

  it('全局 admin 访问管理区 /admin/* → 放行', async () => {
    const auth = useAuthStore()
    auth.status = 'authed'
    auth.user = { username: 'alice', isAdmin: true }

    const to = route({ name: 'admin-audit', fullPath: '/admin/audit', meta: { admin: true } })
    const result = await sessionGuard(to)
    expect(result).toBe(true)
  })

  it('新库打开登录页进入 Setup，升级库打开 Setup 进入登录页', async () => {
    const auth = useAuthStore()
    auth.status = 'guest'
    auth.user = null

    globalThis.fetch = vi.fn().mockResolvedValue(new Response(JSON.stringify({ setup_needed: true }), {
      status: 200,
      headers: { 'Content-Type': 'application/json' },
    }))
    expect(await sessionGuard(route({ name: 'login', meta: { public: true } }))).toEqual({ name: 'setup' })
    expect(await sessionGuard(route({ name: 'setup', meta: { public: true } }))).toBe(true)

    auth.clear()
    globalThis.fetch = vi.fn().mockResolvedValue(new Response(JSON.stringify({ setup_needed: false }), {
      status: 200,
      headers: { 'Content-Type': 'application/json' },
    }))
    expect(await sessionGuard(route({ name: 'setup', meta: { public: true } }))).toEqual({ name: 'login' })
    expect(await sessionGuard(route({ name: 'login', meta: { public: true } }))).toBe(true)
  })

  it('404 未登录时放行', async () => {
    const auth = useAuthStore()
    auth.status = 'guest'
    auth.user = null

    expect(await sessionGuard(route({ name: 'not-found', meta: { public: true } }))).toBe(true)
  })
})
