import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'
import { server } from '@/mocks/node'
import { createHandlers } from '@/mocks/handlers'

const path = '/api/v1/config/s3'
function request(method = 'GET', body?: unknown, user?: string, url = path) {
  return fetch(url, { method, headers: { 'Content-Type': 'application/json', ...(user ? { 'x-sisyphus-mock-user': user } : {}) }, body: body === undefined ? undefined : JSON.stringify(body) })
}
const draft = { build_data_backend: 'local', s3: { endpoint: 'https://s3.example.test', region: 'us-east-1', bucket: 'artifacts', prefix: '', path_style: true, ca_path: null, access_key_id: 'private-access-key', secret_access_key: 'private-secret-key' } }
describe('build storage mock contract', () => {
  beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
  afterEach(() => server.resetHandlers())
  afterAll(() => server.close())
  it('authorizes admin, tests drafts without saving, keeps credentials and reports pending state', async () => {
    server.use(...createHandlers({ authEnforced: true }))
    for (const method of ['GET', 'PUT']) {
      expect((await request(method, method === 'PUT' ? draft : undefined)).status).toBe(401)
      expect((await request(method, method === 'PUT' ? draft : undefined, 'alice')).status).toBe(403)
    }
    const initial = await (await request('GET', undefined, 'admin')).json()
    expect((await request('POST', draft, 'admin', `${path}/test-connection`)).status).toBe(200)
    expect(await (await request('GET', undefined, 'admin')).json()).toEqual(initial)
    const saved = await (await request('PUT', draft, 'admin')).json()
    expect(saved.saved.build_data_backend).toBe('local')
    expect(saved.saved.s3.credentials_configured).toBe(true)
    expect(saved.effective.s3).toBeNull()
    expect(saved.restart_required).toBe(true)
    const { access_key_id: _access, secret_access_key: _secret, ...publicFields } = draft.s3
    const kept = await (await request('PUT', { build_data_backend: 's3', s3: publicFields }, 'admin')).json()
    expect(kept.saved.s3.credentials_configured).toBe(true)
    expect(kept.effective.build_data_backend).toBe('local')
    expect((await request('PUT', { ...draft, s3: { ...draft.s3, endpoint: 'https://key:secret@example.test' } }, 'admin')).status).toBe(422)
    expect(await (await request('GET', undefined, 'admin')).json()).toEqual(kept)
    const audit = await (await request('GET', undefined, 'admin', '/api/v1/audit')).json()
    expect(JSON.stringify([saved, kept, audit])).not.toContain('private-secret-key')
    expect(JSON.stringify([saved, kept, audit])).not.toContain('private-access-key')
  })
  it('activates advanced Setup storage immediately and keeps default local', async () => {
    server.use(...createHandlers({ authEnforced: true }))
    expect((await request('POST', { token: 'setup-token' }, undefined, '/api/v1/auth/setup/verify')).status).toBe(204)
    expect((await request('POST', { database_backend: 'sqlite' }, undefined, '/api/v1/auth/setup/database')).status).toBe(200)
    expect((await request('POST', { username: 'owner', password: 'owner-password', s3: { ...draft.s3, secret_access_key: '' } }, undefined, '/api/v1/auth/setup/complete')).status).toBe(422)
    expect((await request('POST', { username: 'owner', password: 'owner-password', s3: draft.s3 }, undefined, '/api/v1/auth/setup/complete')).status).toBe(201)
    const state = await (await request('GET', undefined, 'admin')).json()
    expect(state.saved).toEqual(state.effective)
    expect(state.restart_required).toBe(false)
    expect(state.effective.build_data_backend).toBe('local')
    expect(state.configured).toBe(true)
  })
})
