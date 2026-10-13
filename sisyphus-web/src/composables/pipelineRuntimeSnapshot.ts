import { computed, getCurrentScope, onScopeDispose, shallowRef, watch, type Ref } from 'vue'
import { buildsApi, pipelinesApi } from '@/api/client'
import { describeSubmitError } from '@/api/errors'
import type { BuildDetailResponse } from '@/api/types'
import { settledPercent } from '@/utils/format'

export type PipelineRuntimeScope = { kind: 'global' } | { kind: 'project'; project: string }
export interface PipelineKey { readonly project: string; readonly pipeline: string }
export interface PipelineRuntimeRow extends PipelineKey {
  readonly latest: Readonly<{
    number: number
    status: 'queued' | 'running' | 'succeeded' | 'failed' | 'timeout' | 'cancelled'
    trigger: 'manual' | 'cron' | 'poll'
    started_at: number | null
    finished_at: number | null
  }> | null
  readonly total: number
  readonly rate: string | null
  readonly avgDurationMs: number | null
  readonly progress: number | null
  readonly currentDurationMs: number | null
  readonly currentStep: string | null
  readonly available: boolean
  readonly stale: boolean
  readonly error: string | null
  readonly updatedAt: number | null
}
export interface PipelineRuntimeState {
  readonly rows: readonly PipelineRuntimeRow[]
  readonly loading: boolean
  readonly refreshing: boolean
  readonly updatedAt: number | null
  readonly error: string | null
  readonly stale: boolean
}

const POLL_MS = 5000
const CONCURRENCY = 4
const WINDOW = 20
const keyOf = (key: PipelineKey) => JSON.stringify([key.project, key.pipeline])
const scopeKeyOf = (scope: PipelineRuntimeScope) => scope.kind === 'global' ? 'global' : JSON.stringify(['project', scope.project])
const isLive = (row: PipelineRuntimeRow) => row.latest?.status === 'queued' || row.latest?.status === 'running'

function emptyRow(key: PipelineKey): PipelineRuntimeRow {
  return Object.freeze({ ...key, latest: null, total: 0, rate: null, avgDurationMs: null,
    progress: null, currentDurationMs: null, currentStep: null, available: false,
    stale: false, error: null, updatedAt: null })
}

function detailInfo(detail: BuildDetailResponse) {
  const jobs = detail.stages.flatMap(stage => stage.jobs
    .filter(job => job.attempt === detail.attempt).map(job => ({ stage, job })))
  const current = jobs.find(({ job }) => job.status === 'running') ?? jobs.find(({ job }) => job.status === 'failed')
  return {
    progress: detail.status === 'failed'
      ? jobs.length === 0 ? null : Math.round(jobs.filter(({ job }) => job.status === 'succeeded').length / jobs.length * 100)
      : settledPercent(jobs.map(({ job }) => job)),
    currentDurationMs: detail.elapsed_ms,
    currentStep: current == null ? null : current.stage.name === current.job.name
      ? current.job.name : `${current.stage.name} / ${current.job.name}`,
  }
}

function createReadLimiter() {
  let active = 0
  const waiting: (() => void)[] = []
  return async <T>(operation: () => Promise<T>): Promise<T> => {
    if (active >= CONCURRENCY) await new Promise<void>(resolve => waiting.push(resolve))
    else ++active
    try { return await operation() }
    finally {
      const next = waiting.shift()
      if (next) next()
      else --active
    }
  }
}

/** A scope owns the cache, network budget and lifecycle; duplicate consumers share it.
 * Last release removes the cache, so no data survives a navigation/auth boundary.
 */
function createScope(scope: PipelineRuntimeScope) {
  const state = shallowRef<PipelineRuntimeState>(Object.freeze({ rows: Object.freeze([]), loading: true,
    refreshing: false, updatedAt: null, error: null, stale: false }))
  let consumers = 0
  let disposed = false
  let generation = 0
  let controller = new AbortController()
  // Optional details have a separate budget so they cannot hold up inventory statistics.
  const readStats = createReadLimiter()
  const readDetail = createReadLimiter()
  let pending = 0
  let timer: ReturnType<typeof setTimeout> | undefined
  let fullRead: Promise<void> | undefined
  let inventoryPending = false
  let initialReadError: string | null = null
  const inFlight = new Map<string, Promise<void>>()
  const targetedReads = new Map<string, Promise<void>>()

  function publish(patch: Partial<PipelineRuntimeState>) {
    if (disposed) return
    const next = { ...state.value, ...patch }
    state.value = Object.freeze({ ...next, stale: next.rows.some(row => row.stale) })
  }
  function schedule() {
    if (timer !== undefined) clearTimeout(timer)
    timer = undefined
    if (disposed || inventoryPending || document.visibilityState === 'hidden' || !state.value.rows.some(isLive)) return
    timer = setTimeout(() => {
      timer = undefined
      void refreshLive()
      // A held optional detail must not control the next tick for other rows.
      schedule()
    }, POLL_MS)
  }
  function replace(row: PipelineRuntimeRow, version: number) {
    if (disposed || version !== generation) return
    publish({ rows: Object.freeze(state.value.rows.map(old => keyOf(old) === keyOf(row) ? Object.freeze(row) : old)),
      loading: row.available ? false : state.value.loading,
      error: row.available ? null : state.value.error,
      updatedAt: row.available && !row.stale ? row.updatedAt : state.value.updatedAt })
    schedule()
  }
  function readRow(key: PipelineKey): Promise<void> {
    const version = generation
    const signal = controller.signal
    const requestKey = `${version}:${keyOf(key)}`
    const existing = inFlight.get(requestKey)
    if (existing) return existing
    ++pending
    publish({ refreshing: true })
    const read = (async () => {
      if (disposed || version !== generation) return
      const previous = state.value.rows.find(row => keyOf(row) === keyOf(key)) ?? emptyRow(key)
      try {
        const stats = await readStats(() => pipelinesApi.stats(key.project, key.pipeline, WINDOW, signal))
        if (disposed || version !== generation) return
        const latest = stats.latest_build == null ? null : Object.freeze({ ...stats.latest_build })
        // Project workspace rows show summaries; only the global view displays runtime detail.
        const needsDetail = scope.kind === 'global' && (latest?.status === 'running' || latest?.status === 'failed')
        const retained = needsDetail && latest != null && previous.latest?.number === latest.number && previous.latest.status === latest.status
          ? { progress: previous.progress, currentDurationMs: previous.currentDurationMs, currentStep: previous.currentStep,
            stale: previous.stale, error: previous.error } : {}
        const row: PipelineRuntimeRow = { ...emptyRow(key), ...retained, latest, total: stats.total_builds,
          rate: stats.success_rate == null ? null : `${stats.success_rate}%`, avgDurationMs: stats.avg_duration_ms,
          available: true, updatedAt: Date.now() }
        // Publish usable statistics before optional detail arrives; a slow detail cannot
        // hide the primary latest-build fact or the first usable row.
        replace(row, version)
        if (needsDetail && latest != null) {
          try {
            const detail = await readDetail(() => buildsApi.detail(key.project, key.pipeline, latest.number, signal))
            replace({ ...row, ...detailInfo(detail), stale: false, error: null, updatedAt: Date.now() }, version)
          } catch (err) {
            replace({ ...row, stale: true, error: describeSubmitError(err) }, version)
          }
        }
      } catch (err) {
        if (disposed || version !== generation) return
        // Every failed read is unavailable/stale, including 403/404. If no row
        // is usable after first load, the caller needs a page-level retry error.
        replace({ ...previous, stale: true, error: describeSubmitError(err) }, version)
        if (!previous.available && !state.value.rows.some(row => row.available)) {
          if (fullRead) initialReadError = describeSubmitError(err)
          else publish({ error: describeSubmitError(err) })
        }
      }
    })().finally(() => {
      inFlight.delete(requestKey)
      --pending
      if (pending === 0 && !fullRead) publish({ refreshing: false })
      schedule()
    })
    inFlight.set(requestKey, read)
    return read
  }
  function refresh(): Promise<void> {
    if (disposed) return Promise.resolve()
    if (fullRead) return fullRead
    const version = ++generation
    controller.abort()
    controller = new AbortController()
    initialReadError = null
    inventoryPending = true
    schedule()
    publish({ refreshing: true, error: null, loading: !state.value.rows.some(row => row.available) })
    fullRead = (async () => {
      try {
        const list = await pipelinesApi.list(controller.signal)
        if (disposed || version !== generation) return
        const previous = new Map(state.value.rows.map(row => [keyOf(row), row]))
        const keys = list.items.filter(key => scope.kind === 'global' || key.project === scope.project)
        publish({ rows: Object.freeze(keys.map(key => previous.get(keyOf(key)) ?? emptyRow({ project: key.project, pipeline: key.pipeline }))) })
        inventoryPending = false
        await Promise.all(keys.map(key => readRow(key)))
        if (disposed || version !== generation) return
        const usable = state.value.rows.some(row => row.available)
        publish({ error: usable ? null : initialReadError, loading: false })
      } catch (err) {
        if (version !== generation) return
        const reason = describeSubmitError(err)
        publish({ rows: Object.freeze(state.value.rows.map(row => Object.freeze({ ...row, stale: true, error: reason }))),
          loading: false, error: state.value.rows.some(row => row.available) ? null : reason })
      }
    })().finally(() => {
      inventoryPending = false
      fullRead = undefined
      publish({ refreshing: pending > 0, loading: false })
      schedule()
    })
    return fullRead
  }
  async function refreshLive() {
    if (disposed || document.visibilityState === 'hidden' || inventoryPending) return
    await Promise.all(state.value.rows.filter(isLive).map(readRow))
    schedule()
  }
  function refreshRow(key: PipelineKey): Promise<void> {
    if (disposed || !state.value.rows.some(row => keyOf(row) === keyOf(key))) return Promise.resolve()
    const version = generation
    const requestKey = `${version}:${keyOf(key)}`
    const targeted = targetedReads.get(requestKey)
    if (targeted) return targeted
    // An action may have committed after an automatic/initial read started.
    // Coalesce targeted callers, but never satisfy them with a pre-action read.
    const previous = inFlight.get(requestKey)
    const read = (async () => {
      if (previous) await previous
      if (disposed || version !== generation) return
      await readRow(key)
    })().finally(() => targetedReads.delete(requestKey))
    targetedReads.set(requestKey, read)
    return read
  }
  function visibilityChanged() {
    if (document.visibilityState === 'hidden') schedule()
    else void refreshLive()
  }
  document.addEventListener('visibilitychange', visibilityChanged)
  return {
    state, refresh,
    refreshRow,
    acquire: () => { ++consumers },
    release: () => {
      if (--consumers > 0) return
      disposed = true
      ++generation
      controller.abort()
      if (timer !== undefined) clearTimeout(timer)
      document.removeEventListener('visibilitychange', visibilityChanged)
      scopes.delete(scopeKeyOf(scope))
    },
  }
}

const scopes = new Map<string, ReturnType<typeof createScope>>()

/** The only runtime read seam: immutable rows and lifecycle state, full/targeted
 * refresh. A reactive scope drops the previous consumer before acquiring the next.
 */
export function createPipelineRuntimeSnapshot(scope: PipelineRuntimeScope | Ref<PipelineRuntimeScope>) {
  const entry = shallowRef<ReturnType<typeof createScope>>()
  let disposed = false
  const stop = watch(() => 'value' in scope ? scope.value : scope, next => {
    if (entry.value && scopes.get(scopeKeyOf(next)) === entry.value) return
    entry.value?.release()
    const key = scopeKeyOf(next)
    const cached = scopes.get(key)
    const shared = cached ?? createScope({ ...next })
    scopes.set(key, shared)
    shared.acquire()
    entry.value = shared
    if (!cached) void shared.refresh()
  }, { immediate: true, flush: 'sync', deep: true })
  const runtime = {
    state: computed(() => entry.value!.state.value),
    refresh: () => disposed ? Promise.resolve() : entry.value!.refresh(),
    refreshRow: (key: PipelineKey) => disposed ? Promise.resolve() : entry.value!.refreshRow(key),
    dispose: () => {
      if (disposed) return
      disposed = true
      stop()
      entry.value!.release()
    },
  }
  if (getCurrentScope()) onScopeDispose(runtime.dispose)
  return runtime
}
