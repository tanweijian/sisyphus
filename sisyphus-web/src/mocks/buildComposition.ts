import type { BuildSummaryResponse } from '@/api/types'
import { buildSummaries, projectBuildSummaries, buildDetailOf, buildSummaryAt } from './fixtures/builds'
import { artifactsOf, archivedLogHistory } from './fixtures/artifacts'
import { allDynamicSummaries, dynamicSummaries, dynamicDetail, dynamicArtifacts, logHistory } from './engine'

/** fixture + 动态构建合并（同号动态优先——from_failed 重跑以动态态接管）。
 *  构建列表与统计端点共用的单一合并点。 */
export function mergedSummaries(project: string, pipeline: string): BuildSummaryResponse[] {
  const byNumber = new Map<number, BuildSummaryResponse>()
  for (const s of [...buildSummaries(project, pipeline), ...dynamicSummaries(project, pipeline)]) {
    byNumber.set(s.number, s)
  }
  return [...byNumber.values()]
}

/** 项目级构建聚合：同一 pipeline/number 的动态构建覆盖 fixture，排序与服务端
 * 契约同形（updated_at DESC，pipeline/number 作为稳定次序）。 */
export function mergedProjectSummaries(project: string): BuildSummaryResponse[] {
  const byRef = new Map<string, BuildSummaryResponse>()
  for (const summary of projectBuildSummaries(project)) {
    byRef.set(`${summary.pipeline_name}#${summary.number}`, summary)
  }
  for (const dynamic of allDynamicSummaries()) {
    if (dynamic.project === project) {
      byRef.set(`${dynamic.pipeline}#${dynamic.summary.number}`, dynamic.summary)
    }
  }
  return [...byRef.values()]
}

/** Dynamic detail wins for the complete project/Pipeline/build identity. */
export function mergedBuildDetail(project: string, pipeline: string, number: number) {
  return dynamicDetail(project, pipeline, number) ?? buildDetailOf(project, pipeline, number)
}

/** An empty dynamic artifact list also wins over fixture artifacts. */
export function mergedBuildArtifacts(project: string, pipeline: string, number: number) {
  const dynamic = dynamicArtifacts(project, pipeline, number)
  if (dynamic != null) return dynamic
  return buildSummaryAt(project, pipeline, number) == null ? null : artifactsOf(project, pipeline, number)
}

/** Retain the EventSource seam's existing non-empty-history fallback. */
export function mergedBuildLogHistory(project: string, pipeline: string, number: number, job: string, attempt: number) {
  const dynamic = logHistory(project, pipeline, number, job, attempt)
  return dynamic.length > 0 ? dynamic : archivedLogHistory(project, pipeline, number, job, attempt)
}
