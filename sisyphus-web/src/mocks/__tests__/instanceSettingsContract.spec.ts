import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'
import { runtimeDefaults } from '@/api/runtimePolicy'
import { server } from '@/mocks/node'
import { createHandlers } from '@/mocks/handlers'

const path = '/api/v1/config/instance'
const defaults = { registration_enabled: false, metrics_auth: true }
const enabled = { registration_enabled: true, metrics_auth: false }
function request(method: string, body?: unknown, user?: string) {
  return fetch(path, { method, headers: { 'Content-Type': 'application/json', ...(user ? { 'x-sisyphus-mock-user': user } : {}) }, body: body === undefined ? undefined : JSON.stringify(body) })
}

describe('instance settings mock contract', () => {
  beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
  afterEach(() => server.resetHandlers())
  afterAll(() => server.close())

  it('authenticates before validation, persists saved values and derives restart differences', async () => {
    server.use(...createHandlers({ authEnforced: true }))
    for (const method of ['GET', 'PUT']) {
      expect((await request(method, method === 'PUT' ? enabled : undefined)).status).toBe(401)
      expect((await request(method, method === 'PUT' ? enabled : undefined, 'alice')).status).toBe(403)
    }
    await request('PUT', defaults, 'admin')
    const updated = await (await request('PUT', enabled, 'admin')).json()
    expect(updated).toEqual({ saved: { ...enabled, runtime: runtimeDefaults }, effective: { ...defaults, runtime: runtimeDefaults }, pending_restart: ['registration_enabled', 'metrics_auth'], restart_required: true })
    for (const invalid of [{ registration_enabled: true }, { registration_enabled: 1, metrics_auth: false }, { ...enabled, extra: true }, null]) {
      expect((await request('PUT', invalid, 'admin')).status).toBe(422)
    }
    expect(await (await request('GET', undefined, 'admin')).json()).toEqual(updated)
    const restored = await (await request('PUT', defaults, 'admin')).json()
    expect(restored.restart_required).toBe(false)
    expect(restored.pending_restart).toEqual([])
  })
})
