import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest'
import { http, HttpResponse } from 'msw'
import { ref } from 'vue'
import { createPipelineRuntimeSnapshot } from '@/composables/pipelineRuntimeSnapshot'
import { server } from '@/mocks/node'

const instances: ReturnType<typeof createPipelineRuntimeSnapshot>[] = []
function snapshot() {
  const instance = createPipelineRuntimeSnapshot({ kind: 'global' })
  instances.push(instance)
  return instance
}

function stats(status = 'queued', number = 1) {
  return {
    window: 20, total_builds: 4, terminal_count: 3, succeeded_count: 2,
    success_rate: 66.7, avg_duration_ms: 12000,
    latest_build: { number, status, trigger: 'manual', started_at: null, finished_at: null },
  }
}

function list(pipelines = ['main']) {
  server.use(http.get('/api/v1/pipelines', () => HttpResponse.json({
    items: pipelines.map(pipeline => ({ project: 'demo', pipeline, updated_at: 0 })),
    total: pipelines.length,
  })))
}

beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
afterEach(() => {
  instances.splice(0).forEach(instance => instance.dispose())
  server.resetHandlers()
  vi.useRealTimers()
  vi.restoreAllMocks()
})
afterAll(() => server.close())

describe('Pipeline runtime snapshot public interface', () => {
  it('loads the authoritative inventory and maps latest build and windowed statistics', async () => {
    list()
    server.use(http.get('/api/v1/projects/demo/pipelines/main/stats', ({ request }) => {
      expect(new URL(request.url).searchParams.get('window')).toBe('20')
      return HttpResponse.json(stats())
    }))
    const runtime = snapshot()
    expect(runtime.state.value.loading).toBe(true)
    await runtime.refresh()
    expect(runtime.state.value).toMatchObject({ loading: false, refreshing: false, error: null })
    expect(runtime.state.value.rows).toMatchObject([{
      project: 'demo', pipeline: 'main', latest: { number: 1, status: 'queued' },
      total: 4, rate: '66.7%', avgDurationMs: 12000, progress: null, stale: false,
    }])
    expect(runtime.state.value.updatedAt).toEqual(expect.any(Number))
  })

  it('retains known rows on a partial refresh failure and recovers through targeted refresh', async () => {
    list(['main', 'release'])
    let failing = false
    server.use(http.get('/api/v1/projects/demo/pipelines/:pipeline/stats', ({ params }) =>
      failing && params.pipeline === 'main'
        ? HttpResponse.json({ code: 'INTERNAL', message: 'temporarily unavailable', detail: null }, { status: 500 })
        : HttpResponse.json(stats('queued', params.pipeline === 'main' ? 7 : 8))))
    const runtime = snapshot()
    await runtime.refresh()
    failing = true
    await runtime.refresh()
    expect(runtime.state.value.error).toBeNull()
    expect(runtime.state.value.rows[0]).toMatchObject({ latest: { number: 7, status: 'queued' }, stale: true, error: 'temporarily unavailable' })
    expect(runtime.state.value.rows[1]).toMatchObject({ latest: { number: 8 }, stale: false })
    failing = false
    await runtime.refreshRow({ project: 'demo', pipeline: 'main' })
    expect(runtime.state.value.rows[0]).toMatchObject({ stale: false, error: null })
  })

  it('merges concurrent scope and row reads across duplicate consumers', async () => {
    list()
    let reads = 0
    let release!: () => void
    const gate = new Promise<void>(resolve => { release = resolve })
    server.use(http.get('/api/v1/projects/demo/pipelines/main/stats', async () => {
      ++reads
      await gate
      return HttpResponse.json(stats())
    }))
    const first = snapshot()
    const second = snapshot()
    const loads = [first.refresh(), second.refresh()]
    await vi.waitFor(() => expect(reads).toBe(1))
    release()
    await Promise.all(loads)
    expect(reads).toBe(1)
    expect(first.state.value).toEqual(second.state.value)
    await Promise.all([first.refreshRow({ project: 'demo', pipeline: 'main' }), second.refreshRow({ project: 'demo', pipeline: 'main' })])
    expect(reads).toBe(2)
    first.dispose()
    await second.refreshRow({ project: 'demo', pipeline: 'main' })
    expect(reads).toBe(3)
  })

  it('bounds initial requests and keeps inventory order despite reversed response arrival', async () => {
    list(['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i'])
    let active = 0
    let maximum = 0
    const release = new Map<string, () => void>()
    server.use(http.get('/api/v1/projects/demo/pipelines/:pipeline/stats', async ({ params }) => {
      ++active
      maximum = Math.max(maximum, active)
      await new Promise<void>(resolve => release.set(String(params.pipeline), resolve))
      --active
      return HttpResponse.json(stats())
    }))
    const runtime = snapshot()
    const loaded = runtime.refresh()
    await vi.waitFor(() => expect(release.size).toBeGreaterThan(1))
    expect(release.size).toBeLessThan(9)
    // The first completed row is usable while the rest of the inventory is loading.
    const firstBatch = [...release.keys()]
    release.get(firstBatch.at(-1)!)!()
    await vi.waitFor(() => expect(runtime.state.value.loading).toBe(false))
    expect(runtime.state.value.refreshing).toBe(true)
    for (let completed = 0; completed < 9;) {
      for (const [key, resolve] of [...release]) { release.delete(key); resolve(); ++completed }
      if (completed < 9) await vi.waitFor(() => expect(release.size).toBeGreaterThan(0))
    }
    await loaded
    expect(maximum).toBeLessThanOrEqual(4)
    expect(runtime.state.value.rows.map(row => row.pipeline)).toEqual(['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i'])
  })

  it('makes every row usable while optional live details are still pending', async () => {
    list(['a', 'b', 'c', 'd', 'e', 'f'])
    let release!: () => void
    const gate = new Promise<void>(resolve => { release = resolve })
    server.use(
      http.get('/api/v1/projects/demo/pipelines/:pipeline/stats', ({ params }) =>
        HttpResponse.json(stats(['a', 'b', 'c', 'd'].includes(String(params.pipeline)) ? 'running' : 'succeeded'))),
      http.get('/api/v1/projects/demo/pipelines/:pipeline/builds/1', async () => {
        await gate
        return HttpResponse.json({ status: 'running', attempt: 1, elapsed_ms: 1000, stages: [] })
      }),
    )
    const runtime = snapshot()
    const loaded = runtime.refresh()
    try {
      await vi.waitFor(() => expect(runtime.state.value.rows.filter(row => row.available)).toHaveLength(6))
      expect(runtime.state.value.refreshing).toBe(true)
    } finally { release(); await loaded }
  })

  it('continues polling other live rows while one optional detail is pending', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] })
    vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible')
    list(['main', 'release'])
    let status = 'queued'
    let detailStarted = false
    let release!: () => void
    const gate = new Promise<void>(resolve => { release = resolve })
    server.use(
      http.get('/api/v1/projects/demo/pipelines/:pipeline/stats', ({ params }) =>
        HttpResponse.json(stats(params.pipeline === 'main' ? 'running' : status))),
      http.get('/api/v1/projects/demo/pipelines/:pipeline/builds/1', async ({ params }) => {
        if (params.pipeline === 'main') { detailStarted = true; await gate }
        return HttpResponse.json({ status: 'running', attempt: 1, elapsed_ms: 1000, stages: [] })
      }),
    )
    const runtime = snapshot()
    const loaded = runtime.refresh()
    try {
      await vi.waitFor(() => expect(runtime.state.value.rows.filter(row => row.available)).toHaveLength(2))
      await vi.waitFor(() => expect(detailStarted).toBe(true))
      status = 'running'
      await vi.advanceTimersByTimeAsync(5000)
      await vi.waitFor(() => expect(runtime.state.value.rows[1]?.latest?.status).toBe('running'))
      status = 'succeeded'
      await vi.advanceTimersByTimeAsync(5000)
      await vi.waitFor(() => expect(runtime.state.value.rows[1]?.latest?.status).toBe('succeeded'))
    } finally { release(); await loaded }
  })

  it('reads project summary rows without optional runtime details', async () => {
    list(['main', 'release'])
    let detailReads = 0
    server.use(
      http.get('/api/v1/projects/demo/pipelines/:pipeline/stats', ({ params }) =>
        HttpResponse.json(stats(params.pipeline === 'main' ? 'running' : 'failed'))),
      http.get('/api/v1/projects/demo/pipelines/:pipeline/builds/1', () => {
        ++detailReads
        return HttpResponse.json({ status: 'running', attempt: 1, elapsed_ms: 1000, stages: [] })
      }),
    )
    const runtime = createPipelineRuntimeSnapshot({ kind: 'project', project: 'demo' })
    instances.push(runtime)
    await runtime.refresh()
    expect(runtime.state.value.rows).toMatchObject([
      { latest: { status: 'running' }, available: true, stale: false },
      { latest: { status: 'failed' }, available: true, stale: false },
    ])
    await runtime.refreshRow({ project: 'demo', pipeline: 'main' })
    expect(detailReads).toBe(0)
  })

  it('reports page-level first-load failures including entirely permission-limited inventories', async () => {
    list()
    server.use(http.get('/api/v1/projects/demo/pipelines/main/stats', () =>
      HttpResponse.json({ code: 'INTERNAL', message: 'initial read failed', detail: null }, { status: 500 })))
    const runtime = snapshot()
    await runtime.refresh()
    expect(runtime.state.value).toMatchObject({ loading: false, error: 'initial read failed' })
    server.use(http.get('/api/v1/projects/demo/pipelines/main/stats', () =>
      HttpResponse.json({ code: 'FORBIDDEN', message: 'not permitted', detail: null }, { status: 403 })))
    await runtime.refresh()
    expect(runtime.state.value.error).toBe('not permitted')
    expect(runtime.state.value.rows[0]).toMatchObject({ available: false, stale: true, error: 'not permitted' })
  })

  it('drops slow responses and errors from a previous scope and after disposal', async () => {
    server.use(http.get('/api/v1/pipelines', () => HttpResponse.json({ items: [
      { project: 'old', pipeline: 'main', updated_at: 0 }, { project: 'new', pipeline: 'main', updated_at: 0 },
    ], total: 2 })))
    let release!: () => void
    let oldStarted = false
    const gate = new Promise<void>(resolve => { release = resolve })
    server.use(http.get('/api/v1/projects/:project/pipelines/main/stats', async ({ params }) => {
      if (params.project === 'old') { oldStarted = true; await gate; return HttpResponse.json({}, { status: 500 }) }
      return HttpResponse.json(stats('queued', 22))
    }))
    const scope = ref({ kind: 'project' as const, project: 'old' })
    const runtime = createPipelineRuntimeSnapshot(scope)
    instances.push(runtime)
    const oldRead = runtime.refresh()
    await vi.waitFor(() => expect(oldStarted).toBe(true))
    scope.value = { kind: 'project', project: 'new' }
    await runtime.refresh()
    release()
    await oldRead
    expect(runtime.state.value.rows).toMatchObject([{ project: 'new', latest: { number: 22 } }])
    expect(runtime.state.value.error).toBeNull()
    const before = runtime.state.value
    runtime.dispose()
    await runtime.refresh()
    expect(runtime.state.value).toBe(before)
  })

  it('polls live rows only, pauses hidden pages, coalesces restoration and stops at terminal state', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] })
    let visibility = 'visible'
    vi.spyOn(document, 'visibilityState', 'get').mockImplementation(() => visibility as DocumentVisibilityState)
    list(['main', 'release'])
    let liveReads = 0
    let staticReads = 0
    let status = 'queued'
    server.use(http.get('/api/v1/projects/demo/pipelines/:pipeline/stats', ({ params }) => {
      if (params.pipeline === 'release') { ++staticReads; return HttpResponse.json(stats('succeeded')) }
      ++liveReads
      return HttpResponse.json(stats(status))
    }))
    const runtime = snapshot()
    await runtime.refresh()
    visibility = 'hidden'
    document.dispatchEvent(new Event('visibilitychange'))
    await vi.advanceTimersByTimeAsync(15000)
    expect(liveReads).toBe(1)
    visibility = 'visible'
    document.dispatchEvent(new Event('visibilitychange'))
    document.dispatchEvent(new Event('visibilitychange'))
    await vi.waitFor(() => expect(runtime.state.value.refreshing).toBe(false))
    expect(liveReads).toBe(2)
    status = 'cancelled'
    await vi.advanceTimersByTimeAsync(5000)
    await vi.waitFor(() => expect(runtime.state.value.rows[0]?.latest?.status).toBe('cancelled'))
    await vi.advanceTimersByTimeAsync(20000)
    expect(liveReads).toBe(3)
    expect(staticReads).toBe(1)
    runtime.dispose()
    await vi.advanceTimersByTimeAsync(10000)
    expect(liveReads).toBe(3)
  })

  it('a newer full refresh cannot be overwritten by a slow targeted response', async () => {
    list()
    let reads = 0
    let release!: () => void
    const gate = new Promise<void>(resolve => { release = resolve })
    server.use(http.get('/api/v1/projects/demo/pipelines/main/stats', async () => {
      const request = ++reads
      if (request === 2) { await gate; return HttpResponse.json({}, { status: 500 }) }
      return HttpResponse.json(stats('queued', request))
    }))
    const runtime = snapshot()
    await runtime.refresh()
    const targeted = runtime.refreshRow({ project: 'demo', pipeline: 'main' })
    await vi.waitFor(() => expect(reads).toBe(2))
    await runtime.refresh()
    release()
    await targeted
    expect(runtime.state.value.rows[0]).toMatchObject({ latest: { number: 3 }, stale: false })
    expect(runtime.state.value.error).toBeNull()
  })

  it('keeps running/failed build facts and prior progress when optional detail fails', async () => {
    list()
    let status = 'running'
    let broken = false
    server.use(
      http.get('/api/v1/projects/demo/pipelines/main/stats', () => HttpResponse.json(stats(status))),
      http.get('/api/v1/projects/demo/pipelines/main/builds/1', () => broken
        ? HttpResponse.json({ code: 'INTERNAL', message: 'detail unavailable', detail: null }, { status: 500 })
        : HttpResponse.json({ number: 1, pipeline_name: 'main', status, trigger: 'manual', trigger_by: 'admin',
          attempt: 2, started_at: 0, finished_at: null, cancelled_at: null, elapsed_ms: 9000,
          stages: [{ index: 0, name: 'build', jobs: [
            { name: 'compile', status: 'succeeded', attempt: 2 },
            { name: 'test', status: status === 'failed' ? 'failed' : 'running', attempt: 2 },
            { name: 'lint', status: 'queued', attempt: 2 },
            { name: 'old', status: 'succeeded', attempt: 1 },
          ] }],
        })),
    )
    const runtime = snapshot()
    await runtime.refresh()
    expect(runtime.state.value.rows[0]).toMatchObject({ progress: 33, currentStep: 'build / test', currentDurationMs: 9000 })
    broken = true
    await runtime.refreshRow({ project: 'demo', pipeline: 'main' })
    expect(runtime.state.value.rows[0]).toMatchObject({ latest: { status: 'running' }, progress: 33, stale: true })
    status = 'failed'
    await runtime.refreshRow({ project: 'demo', pipeline: 'main' })
    expect(runtime.state.value.rows[0]).toMatchObject({ latest: { status: 'failed' }, progress: null, stale: true })
    broken = false
    await runtime.refreshRow({ project: 'demo', pipeline: 'main' })
    expect(runtime.state.value.rows[0]).toMatchObject({ latest: { status: 'failed' }, progress: 33, currentStep: 'build / test', stale: false })
  })

  it('retains known detail and stale state until a same-build detail refresh succeeds', async () => {
    list()
    let mode = 'ready'
    let waiting = false
    let release!: () => void
    const gate = new Promise<void>(resolve => { release = resolve })
    server.use(
      http.get('/api/v1/projects/demo/pipelines/main/stats', () => HttpResponse.json(stats('running'))),
      http.get('/api/v1/projects/demo/pipelines/main/builds/1', async () => {
        if (mode === 'failed') return HttpResponse.json({ code: 'INTERNAL', message: 'detail offline', detail: null }, { status: 500 })
        if (mode === 'slow') { waiting = true; await gate }
        return HttpResponse.json({ status: 'running', attempt: 1, elapsed_ms: 9000,
          stages: [{ name: 'build', jobs: [
            { name: 'compile', status: 'succeeded', attempt: 1 },
            { name: 'test', status: 'running', attempt: 1 },
          ] }],
        })
      }),
    )
    const runtime = snapshot()
    await runtime.refresh()
    mode = 'failed'
    await runtime.refreshRow({ project: 'demo', pipeline: 'main' })
    mode = 'slow'
    const refreshed = runtime.refreshRow({ project: 'demo', pipeline: 'main' })
    try {
      await vi.waitFor(() => expect(waiting).toBe(true))
      expect(runtime.state.value.rows[0]).toMatchObject({ latest: { status: 'running' }, progress: 50,
        currentStep: 'build / test', currentDurationMs: 9000, stale: true, error: 'detail offline' })
    } finally { release(); await refreshed }
    expect(runtime.state.value.rows[0]).toMatchObject({ progress: 50, stale: false, error: null })
  })

  it('automatically follows queued-to-running progress and a targeted terminal update stops polling', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] })
    vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible')
    list()
    let status = 'queued'
    let reads = 0
    server.use(
      http.get('/api/v1/projects/demo/pipelines/main/stats', () => { ++reads; return HttpResponse.json(stats(status)) }),
      http.get('/api/v1/projects/demo/pipelines/main/builds/1', () => HttpResponse.json({
        number: 1, pipeline_name: 'main', status: 'running', attempt: 1, elapsed_ms: 5000,
        stages: [{ index: 0, name: 'build', jobs: [
          { name: 'compile', status: 'succeeded', attempt: 1 }, { name: 'test', status: 'running', attempt: 1 },
        ] }],
      })),
    )
    const runtime = snapshot()
    await runtime.refresh()
    status = 'running'
    await vi.advanceTimersByTimeAsync(5000)
    await vi.waitFor(() => expect(runtime.state.value.rows[0]).toMatchObject({ latest: { status: 'running' }, progress: 50, currentStep: 'build / test' }))
    status = 'cancelled'
    await runtime.refreshRow({ project: 'demo', pipeline: 'main' })
    expect(runtime.state.value.rows[0]).toMatchObject({ latest: { status: 'cancelled' }, progress: null, currentStep: null })
    await vi.advanceTimersByTimeAsync(20000)
    expect(reads).toBe(3)
  })

  it('disposal cancels pending reads and prevents late state changes and visibility refresh', async () => {
    let started = false
    let release!: () => void
    const gate = new Promise<void>(resolve => { release = resolve })
    let aborted = false
    server.use(http.get('/api/v1/pipelines', async ({ request }) => {
      started = true
      request.signal.addEventListener('abort', () => { aborted = true })
      await gate
      return HttpResponse.json({ items: [], total: 0 })
    }))
    const runtime = snapshot()
    const loading = runtime.refresh()
    await vi.waitFor(() => expect(started).toBe(true))
    const before = runtime.state.value
    runtime.dispose()
    await loading
    expect(aborted).toBe(true)
    release()
    document.dispatchEvent(new Event('visibilitychange'))
    expect(runtime.state.value).toBe(before)
  })

  it('a failed inventory read has a retryable page error and an empty successful inventory settles loading', async () => {
    server.use(http.get('/api/v1/pipelines', () => HttpResponse.json({ code: 'INTERNAL', message: 'inventory offline', detail: null }, { status: 500 })))
    const runtime = snapshot()
    await runtime.refresh()
    expect(runtime.state.value).toMatchObject({ rows: [], loading: false, error: 'inventory offline' })
    list([])
    await runtime.refresh()
    expect(runtime.state.value).toMatchObject({ rows: [], loading: false, refreshing: false, error: null })
  })

  it('post-action targeted refresh supersedes a read started before the action committed', async () => {
    list()
    let reads = 0
    let status = 'succeeded'
    let release!: () => void
    const gate = new Promise<void>(resolve => { release = resolve })
    server.use(http.get('/api/v1/projects/demo/pipelines/main/stats', async () => {
      const captured = status
      if (++reads === 2) await gate
      return HttpResponse.json(stats(captured, captured === 'queued' ? 2 : 1))
    }))
    const runtime = snapshot()
    await runtime.refresh()
    const beforeAction = runtime.refresh()
    await vi.waitFor(() => expect(reads).toBe(2))
    status = 'queued'
    const afterAction = runtime.refreshRow({ project: 'demo', pipeline: 'main' })
    const duplicate = runtime.refreshRow({ project: 'demo', pipeline: 'main' })
    release()
    await Promise.all([beforeAction, afterAction, duplicate])
    expect(reads).toBe(3)
    expect(runtime.state.value.rows[0]).toMatchObject({ latest: { number: 2, status: 'queued' }, stale: false })
  })
})
