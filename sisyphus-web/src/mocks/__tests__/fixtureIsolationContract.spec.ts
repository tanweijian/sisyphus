import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest'
import { agentsApi, usersApi, buildsApi, overviewApi } from '@/api/client'
import { openLogStream, buildLogStreamUrl, type LogStreamEvent } from '@/api/sse'
import { installMockEventSource } from '../eventSource'
import { resetMockState } from '@/test/resetMockState'
import { request } from '@/test/mockClock'
import { server } from '../node'

describe('mock fixture isolation through the real client (#222)', () => {
  beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
  afterEach(() => server.resetHandlers())
  afterAll(() => server.close())

  // Each case must pass alone, in either order, and in the same environment.
  it.each([1, 2])('starts case %i with the original users and Agent state', async () => {
    expect((await usersApi.list()).map(user => user.username)).toEqual(['admin', 'alice', 'bob'])
    expect(await agentsApi.get('build-02')).toMatchObject({ disabled: false, online: true })
    await usersApi.create({ username: 'isolation-user', password: 'isolation-password' })
    await agentsApi.patch('build-02', { disabled: true })
    expect(await agentsApi.get('build-02')).toMatchObject({ disabled: true, online: false })
  })

  it('discards running builds, timers and log subscriptions before the next environment', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] })
    vi.stubGlobal('EventSource', window.EventSource)
    installMockEventSource()
    const baseline = await request(overviewApi.snapshot())
    const build = await request(buildsApi.trigger('web-app', 'main', {}))
    await vi.advanceTimersByTimeAsync(3000)
    const detail = await request(buildsApi.detail('web-app', 'main', build.number))
    const job = detail.stages.flatMap(stage => stage.jobs).find(job => job.status === 'running')!
    const events: LogStreamEvent[] = []
    const connection = openLogStream(buildLogStreamUrl('web-app', 'main', build.number, job.name, 1), event => events.push(event), () => {})
    try {
      await vi.advanceTimersByTimeAsync(500)
      expect((await request(overviewApi.snapshot())).slots_used).toBe(baseline.slots_used + 1)
      resetMockState()
      await expect(request(buildsApi.detail('web-app', 'main', build.number))).rejects.toMatchObject({ status: 404 })
      const count = events.length
      // Reuse the same identity to expose leaked continuations or subscribers.
      const fresh = await request(buildsApi.trigger('web-app', 'main', {}))
      expect(fresh).toEqual(build)
      await vi.advanceTimersByTimeAsync(3000)
      expect(events).toHaveLength(count)
      await request(buildsApi.cancel('web-app', 'main', fresh.number))
      expect((await request(overviewApi.snapshot())).slots_used).toBe(baseline.slots_used)
    } finally {
      connection.close()
      resetMockState()
      await vi.advanceTimersByTimeAsync(0)
      vi.useRealTimers()
      vi.unstubAllGlobals()
    }
  })
})
