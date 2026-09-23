// 认证态 store 行为测试（ADR-0014/0010，票 B4-T1 会话恢复锚点 + B4-T2
// 登录/登出/空库判定）：
// - `/auth/me` 200 → authed（会话恢复）
// - `/auth/me` 401 → guest（确认未登录）
// - 网络层失败 → unreachable（server 不可达 ≠ 未登录，守卫据此不弹登录）
// - `login` 换 cookie 会话并写用户；`logout` 清认证态
// - `isSetupNeeded` 查询只读状态：true 需引导、false 已完成；网络失败、
//   已登录及 dismiss 后均返回 false。
// 只测外部行为（status 状态迁移），fetch 以 mock 驱动。

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'

import { useAuthStore } from '@/stores/auth'
import { http } from '@/api/http-singleton'

/** 构造 mock JSON 响应（jsdom 无 fetch，需自造 Response 壳）。 */
function jsonResponse(status: number, body: unknown): Response {
  const headers = new Headers({ 'Content-Type': 'application/json' })
  return new Response(JSON.stringify(body), { status, headers })
}

describe('auth store 会话恢复（/auth/me 锚点）', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('me 200 → authed，写入用户与管理员标志', async () => {
    globalThis.fetch = vi.fn().mockResolvedValue(
      jsonResponse(200, { username: 'alice', is_admin: true }),
    )
    const auth = useAuthStore()
    const status = await auth.restore()
    expect(status).toBe('authed')
    expect(auth.isAuthed).toBe(true)
    expect(auth.user).toEqual({ username: 'alice', isAdmin: true })
  })

  it('me 401 → guest（确认未登录）', async () => {
    globalThis.fetch = vi.fn().mockResolvedValue(
      jsonResponse(401, { code: 'UNAUTHORIZED', message: '未认证或会话已过期' }),
    )
    const auth = useAuthStore()
    const status = await auth.restore()
    expect(status).toBe('guest')
    expect(auth.isAuthed).toBe(false)
    expect(auth.user).toBeNull()
  })

  it('网络层失败 → unreachable（非「未登录」）', async () => {
    globalThis.fetch = vi.fn().mockRejectedValue(new TypeError('Failed to fetch'))
    const auth = useAuthStore()
    const status = await auth.restore()
    expect(status).toBe('unreachable')
    expect(auth.isAuthed).toBe(false)
  })
})

describe('auth store 登录/登出闭环（B4-T2）', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('login 成功换会话并写用户（authed）', async () => {
    const fetchMock = vi.fn().mockResolvedValue(
      jsonResponse(200, { username: 'alice', is_admin: true }),
    )
    globalThis.fetch = fetchMock
    const auth = useAuthStore()
    await auth.login('alice', 'secret123')
    expect(auth.isAuthed).toBe(true)
    expect(auth.user).toEqual({ username: 'alice', isAdmin: true })

    // 请求形态：POST /api/v1/auth/login，JSON 凭据体。
    const [url, init] = fetchMock.mock.calls[0] as [string, RequestInit]
    expect(url).toBe('/api/v1/auth/login')
    expect(init.method).toBe('POST')
    expect(JSON.parse(init.body as string)).toEqual({ username: 'alice', password: 'secret123', remember_me: false })
  })

  it('login 失败（401）抛错且不置 authed', async () => {
    globalThis.fetch = vi.fn().mockResolvedValue(
      jsonResponse(401, { code: 'UNAUTHORIZED', message: '用户名或密码错误' }),
    )
    const auth = useAuthStore()
    await expect(auth.login('alice', 'wrong')).rejects.toMatchObject({ code: 'UNAUTHORIZED' })
    expect(auth.isAuthed).toBe(false)
  })

  it('logout 调 POST /auth/logout 并清认证态（服务端失败也清本地态）', async () => {
    const auth = useAuthStore()
    auth.status = 'authed'
    auth.user = { username: 'alice', isAdmin: true }

    const fetchMock = vi.fn().mockResolvedValue(new Response(null, { status: 204 }))
    globalThis.fetch = fetchMock
    await auth.logout()
    expect((fetchMock.mock.calls[0] as [string, RequestInit])[0]).toBe('/api/v1/auth/logout')
    expect(auth.isAuthed).toBe(false)
    expect(auth.user).toBeNull()
    expect(auth.status).toBe('guest')
  })
})

describe('auth store 空库判定（B4-T2，ADR-0010）', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('GET /auth/setup-status true → 需引导，结果缓存复用', async () => {
    const fetchMock = vi.fn().mockResolvedValue(
      jsonResponse(200, { setup_needed: true }),
    )
    globalThis.fetch = fetchMock
    const auth = useAuthStore()
    expect(await auth.isSetupNeeded()).toBe(true)
    // 缓存：不重复探测。
    expect(await auth.isSetupNeeded()).toBe(true)
    expect(fetchMock).toHaveBeenCalledTimes(1)

    const [url, init] = fetchMock.mock.calls[0] as [string, RequestInit]
    expect(url).toBe('/api/v1/auth/setup-status')
    expect(init.method).toBe('GET')
    expect(init.body).toBeUndefined()
  })

  it('GET /auth/setup-status false → 已引导', async () => {
    globalThis.fetch = vi.fn().mockResolvedValue(
      jsonResponse(200, { setup_needed: false }),
    )
    const auth = useAuthStore()
    expect(await auth.isSetupNeeded()).toBe(false)
    expect(auth.isAuthed).toBe(false)
  })

  it('网络层失败 → false（server 不可达不是「需引导」）', async () => {
    globalThis.fetch = vi.fn().mockRejectedValue(new TypeError('Failed to fetch'))
    const auth = useAuthStore()
    expect(await auth.isSetupNeeded()).toBe(false)
  })

  it('已登录不探测（直接 false）', async () => {
    const auth = useAuthStore()
    auth.status = 'authed'
    auth.user = { username: 'alice', isAdmin: false }
    const fetchMock = vi.fn()
    globalThis.fetch = fetchMock
    expect(await auth.isSetupNeeded()).toBe(false)
    expect(fetchMock).not.toHaveBeenCalled()
  })

  it('dismiss 后不探测（用户显式离开引导页）', async () => {
    const auth = useAuthStore()
    auth.dismissSetupFlow()
    const fetchMock = vi.fn()
    globalThis.fetch = fetchMock
    expect(await auth.isSetupNeeded()).toBe(false)
    expect(fetchMock).not.toHaveBeenCalled()
  })

  it('探测缓存随登录/登出失效：登录后清空库态、登出后重新探测', async () => {
    // 首次探测：空库需引导（缓存 true）。
    const fetchMock = vi.fn().mockResolvedValue(
      jsonResponse(200, { setup_needed: true }),
    )
    globalThis.fetch = fetchMock
    const auth = useAuthStore()
    expect(await auth.isSetupNeeded()).toBe(true)
    expect(fetchMock).toHaveBeenCalledTimes(1)

    // 登录（用户表已非空）后：isSetupNeeded 直接 false，不重复探测。
    fetchMock.mockResolvedValue(jsonResponse(200, { username: 'alice', is_admin: true }))
    await auth.login('alice', 'secret123')
    expect(await auth.isSetupNeeded()).toBe(false)

    // 登出后：缓存失效，重新探测（世界可能已变）。
    fetchMock.mockResolvedValue(new Response(null, { status: 204 }))
    await auth.logout()
    fetchMock.mockResolvedValue(jsonResponse(200, { setup_needed: false }))
    expect(await auth.isSetupNeeded()).toBe(false)
    // 调用序：探测(1) + login(2) + logout(3) + 再探测(4)。
    expect(fetchMock).toHaveBeenCalledTimes(4)
  })
})

// 401 落登录态的回跳边界（票 B4-T9 修 boot 探测死循环）：onUnauthorized 仅在
// 「使用中会话过期」（401 前态 authed）回跳登录；boot 探测（me() 401，前态
// unknown）与已 guest 态不回跳——路由由守卫按结果态裁决（空库→/setup、
// guest→/login）。否则 guest 直访 /login 会在挂载前的 window.location.assign
// 里把 /login?redirect=/login 无限嵌套重载（jsdom 的 location.assign 是空
// 操作测不出，真实浏览器才暴露——headless 冒烟抓到）。
describe('auth store 401 回跳边界（B4-T9：仅使用中过期回跳）', () => {
  let assignSpy: ReturnType<typeof vi.fn>

  beforeEach(() => {
    setActivePinia(createPinia())
    // http 单例的 onUnauthorized 引用首个注册 store 的状态（跨用例泄漏）；
    // 置空令本用例的 store 重新注册，回调读到本用例 store 的 status。
    http.onUnauthorized = null
    // jsdom 的 window.location.assign 不可配置、无法 spyOn；以可配置桩替换
    // 整个 location，使回跳经 `window.location.assign` 时命中桩（挂载前
    // useRouter 不可用，redirectToLogin 走 location.assign 分支）。
    assignSpy = vi.fn()
    Object.defineProperty(window, 'location', {
      value: { assign: assignSpy, pathname: '/', search: '' },
      writable: true,
      configurable: true,
    })
    globalThis.fetch = vi.fn()
  })

  afterEach(() => {
    vi.restoreAllMocks()
    http.onUnauthorized = null
  })

  it('boot 探测 me 401（前态 unknown）不回跳登录——守卫按 guest 态裁决', async () => {
    globalThis.fetch = vi.fn().mockResolvedValue(
      jsonResponse(401, { code: 'UNAUTHORIZED', message: '未认证' }),
    )
    const auth = useAuthStore()
    const status = await auth.restore()
    expect(status).toBe('guest')
    expect(assignSpy).not.toHaveBeenCalled()
  })

  it('使用中会话过期（前态 authed，数据端点 401）回跳登录', async () => {
    const auth = useAuthStore()
    auth.status = 'authed'
    auth.user = { username: 'alice', isAdmin: false }
    globalThis.fetch = vi.fn().mockResolvedValue(
      jsonResponse(401, { code: 'UNAUTHORIZED', message: '会话已过期' }),
    )
    // 任意受保护端点 401（非 auth/login、auth/setup）触发 onUnauthorized。
    await http.get('projects').catch(() => {})
    expect(assignSpy).toHaveBeenCalledOnce()
    expect(auth.isAuthed).toBe(false)
  })
})
