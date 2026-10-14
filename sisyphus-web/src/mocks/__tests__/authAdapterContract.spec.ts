import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'
import { authApi } from '@/api/client'

import { createHandlers, SESSION_COOKIE } from '@/mocks/handlers'
import { server } from '@/mocks/node'

describe('Auth/Session adapter mock contract', () => {
  beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
  afterEach(() => {
    document.cookie = `${SESSION_COOKIE}=; Path=/; Max-Age=0`
    server.resetHandlers()
    server.events.removeAllListeners()
  })
  afterAll(() => server.close())

  it('keeps login response, remember-me cookie, session recovery, and logout on the HTTP seam', async () => {
    server.use(...createHandlers({ authEnforced: true }))

    // Observe transport-only cookie attributes while requests use the real client.
    const cookies: string[] = []
    server.events.on('response:mocked', ({ response }) => {
      const cookie = response.headers.get('set-cookie')
      if (cookie) cookies.push(cookie)
    })
    expect(await authApi.login({ username: 'admin', password: 'demo-password', remember_me: true })).toEqual({ username: 'admin', is_admin: true })
    const cookie = cookies[0]!
    expect(cookie).toContain(`${SESSION_COOKIE}=admin`)
    expect(cookie).toContain('Max-Age=2592000')

    // Node MSW does not install response cookies into jsdom's document jar.
    document.cookie = cookie.split(';')[0]!
    expect(await authApi.me()).toEqual({ username: 'admin', is_admin: true })

    await expect(authApi.logout()).resolves.toBeUndefined()
    expect(cookies.at(-1)).toContain('Max-Age=0')
  })

  it('preserves invalid credential and unauthenticated session payloads', async () => {
    server.use(...createHandlers({ authEnforced: true }))

    await expect(authApi.login({ username: '', password: '' })).rejects.toMatchObject({
      status: 401,
      code: 'INVALID_CREDENTIALS',
      message: '用户名或密码错误',
      detail: null,
    })

    await expect(authApi.me()).rejects.toMatchObject({
      status: 401,
      code: 'UNAUTHORIZED',
      message: '未登录或会话已过期',
      detail: null,
    })
  })
})
