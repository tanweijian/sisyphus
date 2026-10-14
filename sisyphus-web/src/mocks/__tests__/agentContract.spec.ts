// Agent domain contract coverage: exercise the composed MSW seam over real HTTP.
// This keeps Agent, workspace, and cache status behavior reviewable by endpoint.
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'
import { server } from '@/mocks/node'

const BASE = '/api/v1'

function api(url: string, method: string, body?: unknown): Promise<Response> {
  return fetch(`${BASE}${url}`, {
    method,
    headers: { 'Content-Type': 'application/json', 'x-sisyphus-mock-user': 'admin' },
    body: body === undefined ? undefined : JSON.stringify(body),
  })
}

describe('Agent domain mock contract', () => {
  beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
  afterEach(() => server.resetHandlers())
  afterAll(() => server.close())

  it('lists and creates an Agent with one-time credentials', async () => {
    const list = await api('/agents', 'GET')
    expect(list.status).toBe(200)
    expect((await list.json()) as unknown[]).toHaveLength(7)

    const created = await api('/agents', 'POST', {
      name: 'contract-agent',
      custom_labels: ['region=cn'],
      max_concurrency: 2,
    })
    expect(created.status).toBe(201)
    const body = (await created.json()) as { token: string; register_code: string; agent: { name: string; online: boolean } }
    expect(body.token).toMatch(/^sis_[a-z2-7]{43}$/)
    expect(body.register_code).toContain('contract-agent')
    expect(body.agent).toMatchObject({ name: 'contract-agent', online: false })
  })

  it('reads and patches an Agent while preserving state transitions', async () => {
    await api('/agents', 'POST', { name: 'contract-agent-patch' })
    const detail = await api('/agents/contract-agent-patch', 'GET')
    expect(detail.status).toBe(200)
    expect((await detail.json()) as { name: string }).toMatchObject({ name: 'contract-agent-patch' })

    const patched = await api('/agents/contract-agent-patch', 'PATCH', { disabled: true })
    expect(patched.status).toBe(200)
    expect((await patched.json()) as { disabled: boolean; online: boolean }).toMatchObject({ disabled: true, online: false })
  })

  it('serves workspace/cache through online Agent and rejects offline Agent', async () => {
    const workspace = await api('/agents/build-02/workspace/list', 'POST')
    expect(workspace.status).toBe(200)
    expect((await workspace.json()) as { entries: unknown[] }).toHaveProperty('entries')

    const cache = await api('/agents/build-02/cache/list', 'POST')
    expect(cache.status).toBe(200)
    expect((await cache.json()) as { entries: unknown[] }).toHaveProperty('entries')

    expect((await api('/agents/build-04/workspace/list', 'POST')).status).toBe(409)
    expect((await api('/agents/build-04/cache/delete', 'POST')).status).toBe(409)
  })

  it('returns stable 404 for unknown Agent operations', async () => {
    const response = await api('/agents/unknown-agent/workspace/clean', 'POST')
    expect(response.status).toBe(404)
    expect((await response.json()) as { code: string }).toMatchObject({ code: 'AGENT_NOT_FOUND' })
  })
})
