// Agent domain contract coverage: exercise the composed MSW seam over real HTTP.
// This keeps Agent, workspace, and cache status behavior reviewable by endpoint.
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'
import { agentsApi } from '@/api/client'
import { server } from '@/mocks/node'

describe('Agent domain mock contract', () => {
  beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
  afterEach(() => server.resetHandlers())
  afterAll(() => server.close())

  it('lists and creates an Agent with one-time credentials', async () => {
    expect(await agentsApi.list()).toHaveLength(7)

    const body = await agentsApi.create({
      name: 'contract-agent',
      custom_labels: ['region=cn'],
      max_concurrency: 2,
    })
    expect(body.token).toMatch(/^sis_[a-z2-7]{43}$/)
    expect(body.register_code).toContain('contract-agent')
    expect(body.agent).toMatchObject({ name: 'contract-agent', online: false })
  })

  it('reads and patches an Agent while preserving state transitions', async () => {
    await agentsApi.create({ name: 'contract-agent-patch' })
    expect(await agentsApi.get('contract-agent-patch')).toMatchObject({ name: 'contract-agent-patch' })

    expect(await agentsApi.patch('contract-agent-patch', { disabled: true })).toMatchObject({ disabled: true, online: false })
  })

  it('serves workspace/cache through online Agent and rejects offline Agent', async () => {
    expect(await agentsApi.listWorkspace('build-02')).toHaveProperty('entries')

    expect(await agentsApi.listCache('build-02')).toHaveProperty('entries')

    await expect(agentsApi.listWorkspace('build-04')).rejects.toMatchObject({ status: 409, code: 'AGENT_OFFLINE' })
    await expect(agentsApi.deleteCache('build-04', {})).rejects.toMatchObject({ status: 409, code: 'AGENT_OFFLINE' })
  })

  it('returns stable 404 for unknown Agent operations', async () => {
    await expect(agentsApi.cleanWorkspace('unknown-agent', {})).rejects.toMatchObject({ status: 404, code: 'AGENT_NOT_FOUND' })
  })
})
