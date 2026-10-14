import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { artifactsApi, buildsApi, pipelinesApi, overviewApi, agentsApi, favoritesApi } from '@/api/client'
import { buildLogStreamUrl, openLogStream, type LogStreamEvent } from '@/api/sse'
import { logArchivesApi } from '@/api/logArchives'
import { server } from '@/mocks/node'
import { installMockEventSource } from '@/mocks/eventSource'

// Advance the real HTTP/MSW request delays alongside the same engine clock.
async function request<T>(promise: Promise<T>): Promise<T> {
  let settled = false
  void promise.then(() => { settled = true }, () => { settled = true })
  for (let i = 0; i < 200 && !settled; i++) await vi.advanceTimersByTimeAsync(25)
  if (!settled) throw new Error('HTTP request did not settle')
  return promise
}

describe('Pipeline/Build composition through HTTP and EventSource (#227)', () => {
  const created: { pipeline: string; number: number }[] = []
  beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] })
    vi.stubGlobal('EventSource', window.EventSource)
    installMockEventSource()
  })
  afterEach(async () => {
    const identities = new Map(created.splice(0).map(build => [`${build.pipeline}/${build.number}`, build]))
    for (const build of identities.values()) {
      await request(buildsApi.cancel('web-app', build.pipeline, build.number))
      await request(buildsApi.remove('web-app', build.pipeline, build.number))
    }
    await vi.runOnlyPendingTimersAsync()
    vi.useRealTimers()
    vi.unstubAllGlobals()
    server.resetHandlers()
  })
  afterAll(() => server.close())

  it('fixture log archives replay from the requested sequence through EventSource', async () => {
    const detail = await request(buildsApi.detail('web-app', 'main', 11))
    const job = detail.stages.flatMap(stage => stage.jobs).find(job => job.name === 'compile')!
    expect(await request(logArchivesApi.status('projects/web-app/pipelines/main/builds/11/jobs/compile/attempts/1/logs/status'))).toMatchObject({ state: 'ready' })
    const events: LogStreamEvent[] = []
    const connection = openLogStream(buildLogStreamUrl('web-app', 'main', detail.number, job.name, job.attempt, 2), event => events.push(event), () => {})
    try {
      await vi.advanceTimersByTimeAsync(0)
      expect(events[0]).toMatchObject({ seq: 3 })
      expect(events.at(-1)).toMatchObject({ type: 'job_end', status: 'succeeded' })
    } finally {
      connection.close()
    }
  })

  it('fixture-only reads remain available; from_failed takes over the same identity in lists, stats, detail and artifacts', async () => {
    const before = await request(buildsApi.list('web-app', 'release', { limit: 200 }))
    const fixture = before.items.find(build => build.status === 'failed')!
    expect(fixture).toBeDefined()
    expect(await request(buildsApi.detail('web-app', 'release', fixture.number))).toMatchObject({ status: 'failed' })
    expect((await request(artifactsApi.list('web-app', 'release', fixture.number))).items.length).toBeGreaterThan(0)

    const rerun = await request(buildsApi.rerun('web-app', 'release', fixture.number, { mode: 'from_failed' }))
    created.push({ pipeline: 'release', number: rerun.number })
    expect(rerun).toMatchObject({ number: fixture.number, attempt: 2, status: 'queued' })
    const list = await request(buildsApi.list('web-app', 'release', { limit: 200 }))
    expect(list.total).toBe(before.total)
    expect(list.items.filter(build => build.number === fixture.number)).toEqual([
      expect.objectContaining({ status: 'queued', attempt: 2 }),
    ])
    const project = await request(buildsApi.listProject('web-app', { pipeline: 'release', status: 'queued', limit: 100 }))
    expect(project.items.find(build => build.number === fixture.number)).toMatchObject({ attempt: 2 })
    expect((await request(pipelinesApi.stats('web-app', 'release'))).total_builds).toBe(before.total)
    const detail = await request(buildsApi.detail('web-app', 'release', fixture.number))
    expect(detail).toMatchObject({ status: 'queued', attempt: 2 })
    expect(await request(artifactsApi.list('web-app', 'release', fixture.number))).toEqual({ items: [] })
    await vi.advanceTimersByTimeAsync(60000)
    expect((await request(buildsApi.detail('web-app', 'release', fixture.number))).status).toBe('failed')
    const next = await request(buildsApi.rerun('web-app', 'release', fixture.number, { mode: 'from_failed' }))
    expect(next).toMatchObject({ number: fixture.number, attempt: 3, status: 'queued' })
    await vi.advanceTimersByTimeAsync(3000)
    const restarted = await request(buildsApi.detail('web-app', 'release', fixture.number))
    const job = restarted.stages.flatMap(stage => stage.jobs).find(job => job.status === 'running')!
    const events: LogStreamEvent[] = []
    const connection = openLogStream(buildLogStreamUrl('web-app', 'release', fixture.number, job.name, 3), event => events.push(event), () => {})
    try {
      await vi.advanceTimersByTimeAsync(500)
      expect(events[0]).toMatchObject({ type: 'step_start', seq: 1 })
    } finally {
      connection.close()
    }
  })

  it('dynamic-only trigger progresses to success, produces artifacts and from_scratch creates a fresh build', async () => {
    const accepted = await request(buildsApi.trigger('web-app', 'release', {}))
    created.push({ pipeline: 'release', number: accepted.number })
    expect(accepted.status).toBe('queued')
    await vi.advanceTimersByTimeAsync(2500)
    expect((await request(buildsApi.detail('web-app', 'release', accepted.number))).status).toBe('running')
    await vi.advanceTimersByTimeAsync(60000)
    expect((await request(buildsApi.detail('web-app', 'release', accepted.number))).status).toBe('succeeded')
    const artifacts = await request(artifactsApi.list('web-app', 'release', accepted.number))
    expect(artifacts.items.map(item => item.name)).toEqual(['app-linux-amd64.tar.gz', 'checksums.txt'])
    const rerun = await request(buildsApi.rerun('web-app', 'release', accepted.number, { mode: 'from_scratch' }))
    created.push({ pipeline: 'release', number: rerun.number })
    expect(rerun).toMatchObject({ attempt: 1, status: 'queued' })
    expect(rerun.build_id).not.toBe(accepted.build_id)
    expect((await request(pipelinesApi.stats('web-app', 'release'))).latest_build).toMatchObject({ number: rerun.number, status: 'queued' })
  })

  it('live logs replay and tail through EventSource; cancellation closes the log and releases the slot', async () => {
    const initialSlots = (await request(overviewApi.snapshot())).slots_used
    const accepted = await request(buildsApi.trigger('web-app', 'main', {}))
    created.push({ pipeline: 'main', number: accepted.number })
    expect((await request(favoritesApi.list())).find(item => item.project === 'web-app' && item.pipeline === 'main')?.latest_build).toMatchObject({ number: accepted.number, status: 'queued' })
    await expect(request(buildsApi.remove('web-app', 'main', accepted.number))).rejects.toMatchObject({ status: 409, code: 'CONFLICT' })
    await vi.advanceTimersByTimeAsync(3000)
    const detail = await request(buildsApi.detail('web-app', 'main', accepted.number))
    const job = detail.stages.flatMap(stage => stage.jobs).find(job => job.status === 'running')!
    expect(job).toBeDefined()
    expect((await request(overviewApi.snapshot())).slots_used).toBe(initialSlots + 1)
    const events: LogStreamEvent[] = []
    const connection = openLogStream(buildLogStreamUrl('web-app', 'main', accepted.number, job.name, job.attempt), event => events.push(event), () => {})
    try {
      await vi.advanceTimersByTimeAsync(500)
      expect(events[0]).toMatchObject({ type: 'step_start', seq: 1 })
      expect(events.some(event => event.type === 'output')).toBe(true)
      expect(await request(buildsApi.cancel('web-app', 'main', accepted.number))).toMatchObject({ status: 'cancelled' })
      expect(events.at(-1)).toMatchObject({ type: 'job_end', status: 'cancelled' })
      expect((await request(overviewApi.snapshot())).slots_used).toBe(initialSlots)
      expect((await request(agentsApi.list())).some(agent => agent.active_jobs < 0)).toBe(false)
      expect((await request(buildsApi.detail('web-app', 'main', accepted.number))).status).toBe('cancelled')
      await request(buildsApi.remove('web-app', 'main', accepted.number))
      created.splice(0, 1)
      await expect(request(buildsApi.detail('web-app', 'main', accepted.number))).rejects.toMatchObject({ status: 404, code: 'NOT_FOUND' })
      await expect(request(artifactsApi.list('web-app', 'main', accepted.number))).rejects.toMatchObject({ status: 404, code: 'NOT_FOUND' })
    } finally {
      connection.close()
    }
  })
})
