import type { BuildSummaryResponse, OverviewSnapshotResponse, RecentBuildDto } from '@/api/types'

import { listAgents } from './agents'
import { allFixtureSummaries } from './builds'
import { NOW } from './shared'
import { findPipeline } from './pipelines'

// ---------------------------------------------------------------------------
// 概览快照（从 fixture 派生：stat 卡全量真值 + 三类事实警示 + 最近构建）
// ---------------------------------------------------------------------------

/** 概览快照（从 fixture + 动态构建派生：stat 卡全量真值 + 三类事实警示
 *  + 最近构建）。契约票 #104（W4 裁定）：快照合并动态构建——刚触发的
 *  排队/运行中构建对「最近构建」与队列深度可见（同号动态优先，与构建
 *  列表 handlers 层同一合并规则）。 */
export function overviewSnapshot(
  dynamic: { project: string; pipeline: string; summary: BuildSummaryResponse }[] = [],
): OverviewSnapshotResponse {
  const AGENTS = listAgents()
  const online = AGENTS.filter((a) => a.online && !a.disabled)
  const slotsTotal = online.reduce((sum, a) => sum + a.max_concurrency, 0)
  const slotsUsed = online.reduce((sum, a) => sum + a.active_jobs, 0)

  // fixture + 动态合并（同号动态优先；被删 fixture 构建摘除）。
  const byRef = new Map<string, { project: string; pipeline: string; summary: BuildSummaryResponse }>()
  for (const fixture of allFixtureSummaries()) {
    byRef.set(fixture.project + '/' + fixture.pipeline + '#' + fixture.summary.number, fixture)
  }
  for (const d of dynamic) {
    byRef.set(`${d.project}/${d.pipeline}#${d.summary.number}`, d)
  }
  const merged = [...byRef.values()]

  const terminal = { succeeded: 0, failed: 0, cancelled: 0, timeout: 0 }
  const today = { succeeded: 0, failed: 0, cancelled: 0, timeout: 0 }
  const todayStart = new Date(NOW)
  todayStart.setHours(0, 0, 0, 0)
  const todayStartMs = todayStart.getTime()
  const tomorrowStart = new Date(todayStart)
  tomorrowStart.setDate(tomorrowStart.getDate() + 1)
  const tomorrowStartMs = tomorrowStart.getTime()
  let queueDepth = 0
  for (const r of merged) {
    const s = r.summary.status
    if (s === 'succeeded' || s === 'failed' || s === 'cancelled' || s === 'timeout') {
      terminal[s] += 1
      const finishedAt = r.summary.finished_at
      if (finishedAt != null && finishedAt >= todayStartMs && finishedAt < tomorrowStartMs) {
        today[s] += 1
      }
    }
    if (s === 'queued') queueDepth += 1
  }

  // 队列：排队构建逐条归因（gpu 任务 → missing_labels；其余 no_slot）。
  const queueReasons = new Map<string, number>()
  for (const r of merged) {
    if (r.summary.status !== 'queued') continue
    const def = findPipeline(r.project, r.pipeline)
    const firstLabels = def?.stages[0]?.jobs[0]?.labels ?? []
    const missing = firstLabels.some((l) => !AGENTS.some((a) => a.system_labels.includes(l) || a.custom_labels.includes(l)))
    const reason = missing ? 'missing_labels' : 'no_slot'
    queueReasons.set(reason, (queueReasons.get(reason) ?? 0) + 1)
  }

  const recent: RecentBuildDto[] = merged
    .sort((a, b) => (b.summary.finished_at ?? b.summary.started_at ?? 0) - (a.summary.finished_at ?? a.summary.started_at ?? 0))
    .slice(0, 12)
    .map((r) => ({
      project: r.project,
      pipeline: r.pipeline,
      number: r.summary.number,
      status: r.summary.status,
      trigger: r.summary.trigger,
      trigger_by: r.summary.trigger_by,
      started_at: r.summary.started_at,
      finished_at: r.summary.finished_at,
    }))

  return {
    queue_depth: queueDepth,
    queue_reasons: [...queueReasons.entries()].map(([reason, depth]) => ({ reason, depth })),
    agents_online: online.length,
    agents_total: AGENTS.length,
    slots_used: slotsUsed,
    slots_total: slotsTotal,
    builds_terminal: terminal,
    builds_today: today,
    artifact_bytes: 3_214_890_000,
    log_bytes: 1_872_300_000,
    alerts: {
      has_no_match: queueReasons.has('missing_labels'),
      has_offline_agent: AGENTS.some((a) => !a.disabled && !a.online),
      has_draining_incompatible: AGENTS.some((a) => a.draining || !a.version_compatible),
    },
    recent_builds: recent,
  }
}
