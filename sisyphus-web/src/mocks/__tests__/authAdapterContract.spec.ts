import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'

import { createHandlers, SESSION_COOKIE } from '@/mocks/handlers'
import { server } from '@/mocks/node'

const BASE = '/api/v1/auth'

describe('Auth/Session adapter mock contract', () => {
  beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
  afterEach(() => server.resetHandlers())
  afterAll(() => server.close())

  it('keeps login response, remember-me cookie, session recovery, and logout on the HTTP seam', async () => {
    server.use(...createHandlers({ authEnforced: true }))

    const login = await fetch(`${BASE}/login`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ username: 'admin', password: 'demo-password', remember_me: true }),
    })
    expect(login.status).toBe(200)
    expect(await login.json()).toEqual({ username: 'admin', is_admin: true })
    const cookie = login.headers.get('set-cookie')
    expect(cookie).toContain(`${SESSION_COOKIE}=admin`)
    expect(cookie).toContain('Max-Age=2592000')

    const me = await fetch(`${BASE}/me`, { headers: { cookie: cookie!.split(';')[0]! } })
    expect(me.status).toBe(200)
    expect(await me.json()).toEqual({ username: 'admin', is_admin: true })

    const logout = await fetch(`${BASE}/logout`, {
      method: 'POST',
      headers: { cookie: cookie!.split(';')[0]! },
    })
    expect(logout.status).toBe(204)
    expect(logout.headers.get('set-cookie')).toContain('Max-Age=0')
  })

  it('preserves invalid credential and unauthenticated session payloads', async () => {
    server.use(...createHandlers({ authEnforced: true }))

    const invalid = await fetch(`${BASE}/login`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ username: '', password: '' }),
    })
    expect(invalid.status).toBe(401)
    expect(await invalid.json()).toEqual({
      code: 'INVALID_CREDENTIALS',
      message: '用户名或密码错误',
      detail: null,
    })

    const me = await fetch(`${BASE}/me`)
    expect(me.status).toBe(401)
    expect(await me.json()).toEqual({
      code: 'UNAUTHORIZED',
      message: '未登录或会话已过期',
      detail: null,
    })
  })
})
