import type { BuildStatusDto, BuildSummaryResponse, JobStatusDto, TriggerSourceDto } from '@/api/types'

import { allPipelines, GPU_JOB_PROJECT, findPipeline } from './pipelines'
import { mulberry32, NOW } from './shared'
import { collectionReset } from './reset'

// ---------------------------------------------------------------------------
// 构建 fixture：per-pipeline 概要列表（真实规模 + 全状态矩阵），详情/产物
// 按需从概要 + 定义派生（确定性 hash，多次请求结果一致）。
// ---------------------------------------------------------------------------

/** per-pipeline 构建条数（main 多、release 次之、extras 少）。 */
function buildCountFor(pipeline: string): number {
  if (pipeline === 'main') return 13
  if (pipeline === 'release') return 8
  return 5
}

/** 最新一条构建的状态轮换：保证运行中/排队/成功/失败都有「最新」样例。 */
const NEWEST_STATUS_CYCLE: BuildStatusDto[] = ['running', 'queued', 'succeeded', 'failed']
const SECOND_STATUS_CYCLE: BuildStatusDto[] = ['succeeded', 'failed', 'cancelled', 'succeeded']

function randomStatus(rng: () => number): BuildStatusDto {
  const r = rng()
  if (r < 0.58) return 'succeeded'
  if (r < 0.76) return 'failed'
  if (r < 0.86) return 'cancelled'
  if (r < 0.92) return 'timeout'
  if (r < 0.96) return 'running'
  return 'queued'
}

function randomTrigger(rng: () => number): TriggerSourceDto {
  const r = rng()
  if (r < 0.6) return 'manual'
  if (r < 0.85) return 'cron'
  return 'poll'
}

const TRIGGER_ACTORS = ['admin', 'bob', 'alice']

interface BuildRecord {
  key: string
  summary: BuildSummaryResponse
}

const BUILD_RECORDS = new Map<string, BuildRecord[]>()
const ALL_RECORDS: BuildRecord[] = []

// 模块加载时全量生成（确定性；多测试/多请求共享同一份）。
// 空态演示：这些 (project, pipeline) 对保持零构建（构建列表空态）。
const EMPTY_PIPELINES = new Set(['empty-repo/main', 'empty-repo/release', 'docs-site/release'])

{
  let seed = 20260829
  for (const [pipelineIndex, pl] of allPipelines().entries()) {
    const key = `${pl.project}/${pl.name}`
    // 32 位累积推进（Math.imul 防浮点溢出——普通乘法超 2^53 后低位坍缩，
    // 状态轮换会退化成单一值）。
    seed = (Math.imul(seed, 31) + 7) >>> 0
    const rng = mulberry32(seed)
    const count = EMPTY_PIPELINES.has(key) ? 0 : buildCountFor(pl.name)
    const records: BuildRecord[] = []
    for (let i = 0; i < count; i++) {
      const number = count - i // 按号倒序生成（i=0 最新）
      let status: BuildStatusDto
      if (i === 0 && pl.project === GPU_JOB_PROJECT && pl.name === 'main') {
        status = 'queued' // 强制演示：缺 gpu 标签的排队任务（has_no_match）
      } else if (i === 0) {
        // 用流水线序号轮换状态；seed 的模 4 递推只会命中索引 1/2，
        // 会让浏览器演示永远看不到「运行中」和「失败」。
        status = NEWEST_STATUS_CYCLE[pipelineIndex % NEWEST_STATUS_CYCLE.length] as BuildStatusDto
      }
      else if (i === 1) status = SECOND_STATUS_CYCLE[(seed + 1) % SECOND_STATUS_CYCLE.length] as BuildStatusDto
      else status = randomStatus(rng)

      const trigger = randomTrigger(rng)
      const triggerBy = trigger === 'manual' ? (TRIGGER_ACTORS[seed % TRIGGER_ACTORS.length] as string) : 'admin'
      const attempt = status === 'failed' && rng() < 0.3 ? 2 : 1

      // 时间线：最新构建最近；排队未开始；运行中无结束。
      const startedAt =
        status === 'queued' ? null : NOW - (i + 1) * 3600e3 - Math.floor(rng() * 1800e3)
      const durationMs = 60e3 + Math.floor(rng() * 20 * 60e3)
      const finishedAt =
        status === 'succeeded' || status === 'failed' || status === 'timeout'
          ? (startedAt ?? NOW) + durationMs
          : status === 'cancelled'
            ? (startedAt ?? NOW) + Math.floor(durationMs / 2)
            : null
      const cancelledAt = status === 'cancelled' ? finishedAt : null

      const summary: BuildSummaryResponse = {
        number,
        pipeline_name: pl.name,
        status,
        trigger,
        trigger_by: triggerBy,
        attempt,
        started_at: startedAt,
        finished_at: finishedAt,
        cancelled_at: cancelledAt,
        updated_at: finishedAt ?? startedAt ?? NOW - (i + 1) * 3600e3,
      }
      const record: BuildRecord = { key, summary }
      records.push(record)
      ALL_RECORDS.push(record)
    }
    BUILD_RECORDS.set(key, records)
  }
}

export function buildSummaries(project: string, pipeline: string): BuildSummaryResponse[] {
  return (BUILD_RECORDS.get(`${project}/${pipeline}`) ?? [])
    .filter((r) => !DELETED_BUILDS.has(buildRef(r.key, r.summary.number)))
    .map((r) => r.summary)
}

/** 项目范围构建概要（跨 Pipeline 聚合读取的 fixture 源）。 */
export function projectBuildSummaries(project: string): BuildSummaryResponse[] {
  return ALL_RECORDS
    .filter((record) => record.key.startsWith(`${project}/`))
    .filter((record) => !DELETED_BUILDS.has(buildRef(record.key, record.summary.number)))
    .map((record) => record.summary)
}

/** fixture 构建删除（手动删构建，ADR-0013）：记录保留不可真删，改为从
 *  mock 可见面摘除（列表/详情/产物一律 404）。 */
const DELETED_BUILDS = new Set<string>()

const resetRecords = collectionReset(ALL_RECORDS)
export function resetBuildFixtures() {
  resetRecords()
  BUILD_RECORDS.clear()
  for (const record of ALL_RECORDS) {
    const bucket = BUILD_RECORDS.get(record.key) ?? []
    bucket.push(record)
    BUILD_RECORDS.set(record.key, bucket)
  }
  DELETED_BUILDS.clear()
}

function buildRef(project: string, number: number): string {
  return `${project}#${number}`
}

/** 删 fixture 构建：返回是否存在（存在与否决定 handler 204/404）。 */
export function deleteBuildRecord(project: string, pipeline: string, number: number): boolean {
  const key = `${project}/${pipeline}`
  const record = BUILD_RECORDS.get(key)?.find((r) => r.summary.number === number)
  if (record == null) return false
  DELETED_BUILDS.add(buildRef(key, number))
  return true
}

/** 取消 fixture 构建（queued/running → cancelled 终态迁移，与真后端语义
 *  一致）；终态幂等返回原状态。返回 null = 构建不存在/已删。 */
export function cancelFixtureBuild(
  project: string,
  pipeline: string,
  number: number,
): BuildSummaryResponse | null {
  const key = `${project}/${pipeline}`
  const summary = BUILD_RECORDS.get(key)?.find((r) => r.summary.number === number)?.summary
  if (summary == null || DELETED_BUILDS.has(buildRef(key, number))) return null
  if (summary.status === 'queued' || summary.status === 'running') {
    summary.status = 'cancelled'
    summary.cancelled_at = NOW
    summary.finished_at = NOW
    if (summary.started_at == null) summary.started_at = NOW
  }
  return summary
}

export function buildSummaryAt(project: string, pipeline: string, number: number): BuildSummaryResponse | null {
  const key = `${project}/${pipeline}`
  if (DELETED_BUILDS.has(buildRef(key, number))) return null
  return BUILD_RECORDS.get(key)?.find((r) => r.summary.number === number)?.summary ?? null
}

/** 构建详情（fixture 派生）：按构建状态把定义的任务序列摊成状态计划。 */
export function buildDetailOf(project: string, pipeline: string, number: number) {
  const summary = buildSummaryAt(project, pipeline, number)
  const def = findPipeline(project, pipeline)
  if (summary == null || def == null) return null

  const rng = mulberry32(number * 7919 + pipeline.length * 131)
  const flat = def.stages.flatMap((stage, si) => stage.jobs.map((job) => ({ stage, si, job })))
  const total = flat.length

  /** 一次 attempt 的状态计划：给定终态与失败点，产出每任务状态。 */
  function plan(attemptStatus: BuildStatusDto): { status: JobStatusDto; detail: string | null }[] {
    const out: { status: JobStatusDto; detail: string | null }[] = []
    const failIdx = Math.floor(rng() * total)
    for (let i = 0; i < total; i++) {
      if (attemptStatus === 'succeeded') out.push({ status: 'succeeded', detail: null })
      else if (attemptStatus === 'queued') out.push({ status: 'queued', detail: null })
      else if (attemptStatus === 'running') {
        // 至少一个运行中任务；单任务流水线直接从第一个任务开始运行。
        const cur = total === 1 ? 0 : Math.max(1, Math.floor(rng() * total))
        if (i < cur) out.push({ status: 'succeeded', detail: null })
        else if (i === cur) out.push({ status: 'running', detail: null })
        else out.push({ status: 'queued', detail: null })
      } else if (attemptStatus === 'failed') {
        if (i < failIdx) out.push({ status: 'succeeded', detail: null })
        else if (i === failIdx) out.push({ status: 'failed', detail: '步骤退出码 1：命令执行失败（fixture 模拟）' })
        else out.push({ status: 'skipped', detail: null })
      } else if (attemptStatus === 'cancelled') {
        const cur = Math.floor(rng() * total)
        if (i < cur) out.push({ status: 'succeeded', detail: null })
        else if (i === cur) out.push({ status: 'cancelled', detail: '手动取消（fixture 模拟）' })
        else out.push({ status: 'skipped', detail: null })
      } else {
        const cur = Math.floor(rng() * total)
        if (i < cur) out.push({ status: 'succeeded', detail: null })
        else if (i === cur) out.push({ status: 'timeout', detail: '超过任务超时上限，已终止（fixture 模拟）' })
        else out.push({ status: 'skipped', detail: null })
      }
    }
    return out
  }

  // attempt 历史：attempt>1 时前面次数以失败计划并列（from_failed 重跑语义）。
  const attemptPlans: { attempt: number; plan: { status: JobStatusDto; detail: string | null }[] }[] = []
  for (let a = 1; a <= summary.attempt; a++) {
    const last = a === summary.attempt
    const attemptStatus = last ? summary.status : 'failed'
    attemptPlans.push({ attempt: a, plan: plan(attemptStatus) })
  }

  const stages = def.stages.map((stage, si) => {
    const jobs = []
    let idxInStage = 0
    for (const { job } of flat.filter((f) => f.si === si)) {
      for (const { attempt, plan: p } of attemptPlans) {
        const cell = p[flat.findIndex((f) => f.si === si && f.job.name === job.name)] as
          | { status: JobStatusDto; detail: string | null }
          | undefined
        const live = cell?.status === 'running' || cell?.status === 'queued'
        const done = cell?.status === 'succeeded' || cell?.status === 'failed' || cell?.status === 'timeout' || cell?.status === 'cancelled'
        const startedAt =
          cell?.status === 'queued' ? null : (summary.started_at ?? NOW - 60e3) + idxInStage * 30e3 + (attempt - 1) * 1200e3
        const finishedAt = done ? (startedAt as number) + 25e3 + idxInStage * 10e3 : null
        jobs.push({
          id: number * 10000 + si * 1000 + idxInStage * 10 + attempt,
          name: job.name,
          status: (cell?.status ?? 'unknown') as JobStatusDto,
          attempt,
          started_at: startedAt,
          finished_at: finishedAt,
          exit_code: cell?.status === 'failed' ? 1 : done && cell?.status !== 'cancelled' ? 0 : null,
          allow_failure: job.allow_failure ?? false,
          detail: cell?.detail ?? null,
          agent_id: cell?.status === 'queued' ? null : ((number + idxInStage) % 3) + 1,
        })
        if (live) break // 进行中任务尚无后续 attempt
      }
      idxInStage++
    }
    return { index: si, name: stage.name, jobs }
  })

  const elapsed =
    summary.finished_at != null && summary.started_at != null
      ? summary.finished_at - summary.started_at
      : summary.started_at != null
        ? NOW - summary.started_at
        : null

  return {
    number: summary.number,
    pipeline_name: pipeline,
    status: summary.status,
    trigger: summary.trigger,
    trigger_by: summary.trigger_by,
    attempt: summary.attempt,
    started_at: summary.started_at,
    finished_at: summary.finished_at,
    cancelled_at: summary.cancelled_at,
    elapsed_ms: elapsed,
    stages,
  }
}

/** 触发新的 fixture 外动态构建时的起始号（per-pipeline 递增，engine.ts 消费）。 */
export function nextBuildNumber(project: string, pipeline: string): number {
  const maxFixture = Math.max(0, ...buildSummaries(project, pipeline).map((s) => s.number))
  return maxFixture + 1
}

/** Named cross-domain projection; callers cannot mutate the fixture record index. */
export function allFixtureSummaries() {
  return ALL_RECORDS.filter(record => !DELETED_BUILDS.has(buildRef(record.key, record.summary.number)))
    .map(record => ({ project: record.key.split('/')[0]!, pipeline: record.key.split('/')[1]!, summary: record.summary }))
}
