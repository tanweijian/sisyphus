import type { ArchiveStatus, ArtifactResponse, ArtifactSetsResponse, DeletionJobResponse } from '@/api/types'
import type { LogStreamEvent } from '@/api/sse'

import { NOW, mulberry32 } from './shared'
import { collectionReset } from './reset'

import { buildDetailOf } from './builds'
import { findPipeline } from './pipelines'
import { insertAudit } from './admin'

// 产物异步删除队列（后端票 #128 的 demo fixture，#140）。web-app 刻意覆盖
// 四种状态，empty-repo 刻意保持空队列，便于页面演示状态矩阵与空态；任务
// 只通过项目管理员端点暴露，不能跨项目读取或重试。
const ARTIFACT_DELETION_JOBS: DeletionJobResponse[] = [
  {
    id: 101, project_id: 1, project_name: 'web-app', scope: 'build', state: 'queued',
    pipeline_name: 'release', build_number: 19, set_id: null, attempts: 0,
    last_error: null, created_at: NOW - 4_000, updated_at: NOW - 4_000,
  },
  {
    id: 102, project_id: 1, project_name: 'web-app', scope: 'set', state: 'running',
    pipeline_name: 'release', build_number: 18, set_id: 41, attempts: 1,
    last_error: null, created_at: NOW - 3_000, updated_at: NOW - 2_000,
  },
  {
    id: 103, project_id: 1, project_name: 'web-app', scope: 'build', state: 'failed',
    pipeline_name: 'release', build_number: 17, set_id: null, attempts: 2,
    last_error: 'S3 delete timeout', created_at: NOW - 2_000, updated_at: NOW - 1_000,
  },
  {
    id: 104, project_id: 1, project_name: 'web-app', scope: 'project', state: 'completed',
    pipeline_name: null, build_number: null, set_id: null, attempts: 1,
    last_error: null, created_at: NOW - 1_000, updated_at: NOW - 500,
  },
]

/** 项目管理员可见的删除任务清单；返回副本避免页面直接改 fixture。 */
export function artifactDeletionJobsOf(project: string): DeletionJobResponse[] {
  return ARTIFACT_DELETION_JOBS
    .filter((job) => job.project_name === project)
    .sort((a, b) => b.created_at - a.created_at || b.id - a.id)
    .map((job) => ({ ...job }))
}

/** 失败任务显式重试；非失败状态按后端幂等语义原样返回。 */
export function retryArtifactDeletion(project: string, id: number): DeletionJobResponse | null {
  const job = ARTIFACT_DELETION_JOBS.find((item) => item.project_name === project && item.id === id)
  if (job == null) return null
  if (job.state === 'failed') {
    job.state = 'queued'
    job.last_error = null
    job.updated_at = Date.now()
  }
  return { ...job }
}

/** 构建产物（fixture 派生）：成功构建给全部声明产物；失败给已完成任务的。 */
export function artifactsOf(project: string, pipeline: string, number: number): ArtifactResponse[] {
  const detail = buildDetailOf(project, pipeline, number)
  const def = findPipeline(project, pipeline)
  if (detail == null || def == null) return []
  const doneJobs = new Set(
    detail.stages
      .flatMap((s) => s.jobs)
      .filter((j) => j.attempt === detail.attempt && (j.status === 'succeeded' || j.status === 'failed'))
      .map((j) => j.name),
  )
  const rng = mulberry32(number * 104729 + 17)
  const items: ArtifactResponse[] = []
  for (const stage of def.stages) {
    for (const job of stage.jobs) {
      if (!doneJobs.has(job.name)) continue
      for (const up of job.artifact_uploads ?? []) {
        const size = 512e3 + Math.floor(rng() * 40e6)
        items.push({
          name: up.name,
          size,
          sha256: Array.from({ length: 64 }, () => '0123456789abcdef'[Math.floor(rng() * 16)]).join(''),
          created_at: detail.finished_at ?? NOW,
          backend: 'local',
          job_id: null,
          attempt: detail.attempt,
          state: 'ready',
        })
      }
    }
  }
  return items
}

type ArtifactSetItem = ArtifactSetsResponse['items'][number]

/** 已从 mock 可见面移除的目录产物集（异步删除 202 受理后的语义）。 */
const DELETED_ARTIFACT_SETS = new Set<string>()

function artifactSetRef(project: string, pipeline: string, number: number, setId: number): string {
  return `${project}/${pipeline}#${number}/${setId}`
}

function artifactSetFixtureState(number: number, pending: boolean): {
  state: ArtifactSetItem['set']['state']
  availability: ArtifactSetItem['availability']
  entryState: ArtifactSetItem['entries'][number]['state']
} {
  if (pending) {
    return { state: 'pending', availability: 'unavailable', entryState: 'unavailable' }
  }
  switch (((number % 4) + 4) % 4) {
    case 0:
      return { state: 'ready', availability: 'ready', entryState: 'ready' }
    case 1:
      return { state: 'pending', availability: 'unavailable', entryState: 'unavailable' }
    case 2:
      return { state: 'ready', availability: 'missing', entryState: 'missing' }
    default:
      return { state: 'ready', availability: 'unavailable', entryState: 'unavailable' }
  }
}

/** 构建详情的目录产物集 fixture：按构建号轮换全状态矩阵，保持演示可复现。 */
export function artifactSetsOf(project: string, pipeline: string, number: number): ArtifactSetItem[] {
  const detail = buildDetailOf(project, pipeline, number)
  if (detail == null || findPipeline(project, pipeline) == null) return []

  const packageJob = detail.stages
    .flatMap((stage) => stage.jobs)
    .find((job) => job.name === 'package' && job.attempt === detail.attempt)
  if (packageJob == null) return []

  const setId = number * 100 + 41
  if (DELETED_ARTIFACT_SETS.has(artifactSetRef(project, pipeline, number, setId))) return []
  const status = artifactSetFixtureState(
    number,
    packageJob.status === 'queued' || packageJob.status === 'running',
  )
  const path = 'dist/app-linux-amd64.tar.gz'
  const sha256 = '0123456789abcdef'.repeat(4)
  return [
    {
      set: {
        id: setId,
        build_id: number,
        job_id: packageJob.id,
        attempt: packageJob.attempt,
        name: `package-output-${status.state === 'pending' ? 'pending' : status.availability}`,
        state: status.state,
        created_at: detail.finished_at ?? NOW,
      },
      availability: status.availability,
      entries: [
        {
          path,
          kind: 'file',
          size: 4096,
          sha256,
          executable: false,
          artifact_name: status.entryState === 'ready' ? `.set-${setId}-app-linux-amd64.tar.gz` : null,
          state: status.entryState,
        },
      ],
    },
  ]
}

/** 查找单个目录产物集，供删除与文件下载 handler 共享同一 fixture。 */
export function artifactSetOf(
  project: string,
  pipeline: string,
  number: number,
  setId: number,
): ArtifactSetItem | null {
  return artifactSetsOf(project, pipeline, number).find((item) => item.set.id === setId) ?? null
}

/** 异步删除入队后立即从列表/下载面隐藏；返回 false 表示资源不存在。 */
export function deleteArtifactSet(
  project: string,
  pipeline: string,
  number: number,
  setId: number,
): boolean {
  if (artifactSetOf(project, pipeline, number, setId) == null) return false
  DELETED_ARTIFACT_SETS.add(artifactSetRef(project, pipeline, number, setId))
  return true
}

// ---------------------------------------------------------------------------
// 日志归档（票 #142，ADR-0027）：状态与任务执行结果独立。fixture 同时覆盖
// pending / ready / lost，供构建日志页按同一 status 端点选择直播、归档回放
// 或永久丢失提示。project_name 仅用于 mock 内部按 REST 路径定位，不进响应。
// ---------------------------------------------------------------------------

interface FixtureArchiveStatus extends ArchiveStatus {
  project_name: string
}

const LOG_ARCHIVES: FixtureArchiveStatus[] = [
  {
    project_name: 'web-app',
    pipeline_name: 'main',
    build_number: 10,
    job_name: 'unit-test',
    job_id: 10001,
    attempt: 1,
    state: 'pending',
    backend: 'local',
    size: 18_432,
    last_seq: 23,
    execution_finished_at: NOW - 25 * 60e3,
    lost_reason: null,
    lost_at: null,
    agent_name: 'build-04',
    last_seen_at: NOW - 2 * 3600e3,
  },
  {
    project_name: 'web-app',
    pipeline_name: 'main',
    build_number: 11,
    job_name: 'compile',
    job_id: 10002,
    attempt: 1,
    state: 'ready',
    backend: 'local',
    size: 32_768,
    last_seq: 4,
    execution_finished_at: NOW - 90 * 60e3,
    lost_reason: null,
    lost_at: null,
    agent_name: 'build-01',
    last_seen_at: NOW - 15e3,
  },
  {
    project_name: 'web-app',
    pipeline_name: 'main',
    build_number: 9,
    job_name: 'lint',
    job_id: 10003,
    attempt: 1,
    state: 'lost',
    backend: 'local',
    size: 9_216,
    last_seq: 17,
    execution_finished_at: NOW - 4 * 3600e3,
    lost_reason: 'retention_expired',
    lost_at: NOW - 30 * 60e3,
    agent_name: 'build-04',
    last_seen_at: NOW - 2 * 3600e3,
  },
  {
    project_name: 'web-app',
    pipeline_name: 'main',
    build_number: 8,
    job_name: 'audit',
    job_id: 10004,
    attempt: 1,
    state: 'pending',
    backend: 'local',
    size: 4_096,
    last_seq: 8,
    execution_finished_at: NOW - 6 * 3600e3,
    lost_reason: null,
    lost_at: null,
    agent_name: 'build-07',
    last_seen_at: NOW - 30e3,
  },
]

function archiveResponse(row: FixtureArchiveStatus): ArchiveStatus {
  const { project_name: _projectName, ...status } = row
  return { ...status }
}

/** 单任务 attempt 的独立归档状态；未知 attempt 与 Server 的 JSON null 同形。 */
export function archiveStatusOf(
  project: string,
  pipeline: string,
  buildNumber: number,
  job: string,
  attempt: number,
): ArchiveStatus | null {
  const row = LOG_ARCHIVES.find(
    (item) =>
      item.project_name === project &&
      item.pipeline_name === pipeline &&
      item.build_number === buildNumber &&
      item.job_name === job &&
      item.attempt === attempt,
  )
  return row == null ? null : archiveResponse(row)
}

/** 管理积压：只列 pending/lost，pending 优先，每页固定最多 500 条。 */
export function logArchiveBacklog(agent: string | null, offset: number): ArchiveStatus[] {
  return LOG_ARCHIVES
    .filter(
      (item) =>
        (item.state === 'pending' || item.state === 'lost') &&
        (agent == null || item.agent_name === agent),
    )
    .sort((left, right) => {
      if (left.state !== right.state) return left.state === 'pending' ? -1 : 1
      return (right.execution_finished_at ?? 0) - (left.execution_finished_at ?? 0)
    })
    .slice(offset, offset + 500)
    .map(archiveResponse)
}

/** 仅 pending 可标记 lost；状态变更与审计写入保持一个同步临界区。 */
export function markLogArchiveLost(
  jobId: number,
  attempt: number,
  reason: string,
  actor: string,
): ArchiveStatus | null {
  const row = LOG_ARCHIVES.find((item) => item.job_id === jobId && item.attempt === attempt)
  if (row == null || row.state !== 'pending') return null
  row.state = 'lost'
  row.lost_reason = reason
  row.lost_at = Date.now()
  insertAudit(actor, 'log_archive_lost', null, { job_id: jobId, attempt, reason })
  return archiveResponse(row)
}

type ArchivedLogEvent = Exclude<LogStreamEvent, { type: 'log_unavailable' }>

const READY_ARCHIVE_LOG: ArchivedLogEvent[] = [
  {
    type: 'step_start',
    seq: 1,
    step: 0,
    name: 'compile',
    command: 'make compile',
    started_at: NOW - 90 * 60e3,
  },
  {
    type: 'output',
    seq: 2,
    stream: 'stdout',
    text: 'archive replay: compile succeeded',
  },
  { type: 'step_end', seq: 3, step: 0, exit_code: 0, duration_ms: 12_000 },
  { type: 'job_end', seq: 4, status: 'succeeded', exit_code: 0 },
]

/** ready fixture 的归档正文仍从现有 SSE seam 回放，不另造浏览器下载协议。 */
export function archivedLogHistory(
  project: string,
  pipeline: string,
  buildNumber: number,
  job: string,
  attempt: number,
): ArchivedLogEvent[] {
  const status = archiveStatusOf(project, pipeline, buildNumber, job, attempt)
  return status?.state === 'ready' ? READY_ARCHIVE_LOG : []
}

const resetDeletions = collectionReset(ARTIFACT_DELETION_JOBS)
const resetArchives = collectionReset(LOG_ARCHIVES)
export function resetArtifactFixtures() {
  resetDeletions()
  resetArchives()
  DELETED_ARTIFACT_SETS.clear()
}
