import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'
import { server } from '@/mocks/node'
import { createHandlers } from '@/mocks/handlers'

const path = '/api/v1/auth/setup'
const request = (operation: string, body?: unknown) => fetch(`${path}/${operation}`, {
  method: body === undefined ? 'GET' : 'POST', headers: { 'Content-Type': 'application/json' },
  body: body === undefined ? undefined : JSON.stringify(body),
})

describe('database-first setup mock contract', () => {
  beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
  afterEach(() => server.resetHandlers())
  afterAll(() => server.close())

  it('requires preparation, allows correction, redacts credentials and completes once', async () => {
    server.use(...createHandlers({ authEnforced: true }))
    const choice = { database_backend: 'postgresql', postgres: {
      host: 'db.example.test', port: 5433, database: 'sisyphus', username: 'app', password: 'secret-sentinel', tls: 'verify-full',
    } }
    expect((await request('database', choice)).status).toBe(401)
    expect((await request('verify', { token: 'setup-token' })).status).toBe(204)
    const admin = { username: 'owner', password: 'owner-password' }
    expect((await request('complete', admin)).status).toBe(422)
    expect((await request('database', { ...choice, postgres: { ...choice.postgres, password: '' } })).status).toBe(422)
    expect((await (await request('config')).json()).state).toBe('preparation_failed')
    for (let retry = 0; retry < 2; retry++) {
      const prepared = await request('database', choice)
      expect(prepared.status).toBe(200)
      const view = await prepared.json()
      expect(view.state).toBe('database_ready')
      expect(view.database.backend.value).toBe('postgresql')
      expect(view.database.postgres.host.value).toBe('db.example.test')
      expect(view.database.postgres.port.value).toBe(5433)
      expect(view.database.postgres.password).toEqual({ configured: true, source: 'default', editable: false })
      expect(JSON.stringify(view)).not.toContain('secret-sentinel')
    }
    expect((await request('database', { database_backend: 'sqlite' })).status).toBe(422)
    expect((await (await request('config')).json()).state).toBe('database_ready')
    for (const days of [0, -1, 1.5, 106751991168]) {
      expect((await request('complete', { ...admin, retention_days: days })).status).toBe(422)
      expect((await (await request('config')).json()).state).toBe('database_ready')
    }
    const initial = { ...admin, retention_days: 14, log_retention_days: 21 }
    const responses = await Promise.all([request('complete', initial), request('complete', initial)])
    expect(responses.map(response => response.status).sort()).toEqual([201, 404])
    expect(await responses.find(response => response.status === 201)?.json()).toMatchObject({ state: 'completed', restart_required: false })
    expect((await request('config')).status).toBe(404)
    const settings = await (await fetch('/api/v1/config/instance', { headers: { 'x-sisyphus-mock-user': 'admin' } })).json()
    expect(settings.effective.runtime).toMatchObject({ retention_days: 14, log_retention_days: 21 })
    expect(settings.saved).toEqual(settings.effective)
    expect(settings.restart_required).toBe(false)
  })
})
