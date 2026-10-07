import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'
import { server } from '@/mocks/node'
import { createHandlers } from '@/mocks/handlers'

const smtp = '/api/v1/config/smtp'
const instance = '/api/v1/config/instance'
function request(path: string, method = 'GET', body?: unknown, user?: string) {
  return fetch(path, { method, headers: { 'Content-Type': 'application/json', ...(user ? { 'x-sisyphus-mock-user': user } : {}) }, body: body === undefined ? undefined : JSON.stringify(body) })
}
describe('SMTP mock contract', () => {
  beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
  afterEach(() => server.resetHandlers())
  afterAll(() => server.close())
  it('管理员授权、校验、凭据合同与其他设置组一致；审计不存密码', async () => {
    server.use(...createHandlers({ authEnforced: true }))
    for (const method of ['GET', 'PUT']) {
      expect((await request(smtp, method, method === 'PUT' ? {} : undefined)).status).toBe(401)
      expect((await request(smtp, method, method === 'PUT' ? {} : undefined, 'alice')).status).toBe(403)
    }
    const settings = { host: 'mail.example', port: 587, tls: 'starttls', username: 'mailer', from_address: 'ci@example.com' }
    const pending = await (await request(instance, 'PUT', { registration_enabled: true, metrics_auth: false }, 'admin')).json()
    const save = async (extra: Record<string, unknown>) => (await request(smtp, 'PUT', { ...settings, ...extra }, 'admin')).json()
    expect((await save({ password: 'mock-smtp-secret' })).config.password_set).toBe(true)
    expect((await save({ host: 'latest.example' })).config.password_set).toBe(true)
    expect((await save({ password: null })).config.password_set).toBe(true)
    expect((await save({ password: 'replacement-smtp-secret' })).config.password_set).toBe(true)
    const previous = await (await request(smtp, 'GET', undefined, 'admin')).json()
    for (const invalid of [{ host: '' }, { port: 0 }, { port: 65536 }, { port: 1.5 }, { password: 1 }, { tls: 'invalid' }, { extra: true }, { from_address: '' }]) {
      expect((await request(smtp, 'PUT', { ...settings, ...invalid }, 'admin')).status).toBe(422)
    }
    expect(await (await request(smtp, 'GET', undefined, 'admin')).json()).toEqual(previous)
    expect((await save({ password: '' })).config.password_set).toBe(false)
    expect(await (await request(instance, 'GET', undefined, 'admin')).json()).toEqual(pending)
    const audit = await (await request('/api/v1/audit?event=smtp_config_changed', 'GET', undefined, 'admin')).json()
    expect(JSON.stringify(audit)).not.toContain('smtp-secret')
    expect(audit[0].detail.password_changed).toBe(true)
    expect(audit[2].detail.password_changed).toBe(false)
    expect(audit[0].detail).not.toHaveProperty('password')
  })
})
