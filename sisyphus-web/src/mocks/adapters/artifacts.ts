import { http, HttpResponse, delay } from 'msw'
import type {
  ArchiveStatus,
  ArtifactSetsResponse,
  BuildStorageView,
  ConsistencyReport,
  DeletionJobResponse,
} from '@/api/types'
import { jsonError, parseOffsetPage, parsePage, validationError } from '../policy'
import { storageCandidate, type BuildStorageState } from '../buildStorage'

export interface ArtifactFixtures {
  demoS3Backend: { endpoint: string; region: string; bucket: string; prefix: string; path_style: boolean }
  projectId: (name: string) => number
  projectRoleOf: (user: string, project: string) => unknown
  buildSummaryAt: (project: string, pipeline: string, number: number) => { status: string } | null
  artifactSetsOf: (project: string, pipeline: string, number: number) => ArtifactSetsResponse['items']
  artifactSetOf: (project: string, pipeline: string, number: number, setId: number) => ArtifactSetsResponse['items'][number] | null
  deleteArtifactSet: (project: string, pipeline: string, number: number, setId: number) => boolean
  artifactsOf: (project: string, pipeline: string, number: number) => unknown[]
  artifactDeletionJobsOf: (project: string) => DeletionJobResponse[]
  retryArtifactDeletion: (project: string, id: number) => DeletionJobResponse | null
  insertAudit: (actor: string, event: import('@/api/types').AuditEventDto, project: string | null, detail: Record<string, unknown> | null) => void
  buildDetailOf: (project: string, pipeline: string, number: number) => { stages: { jobs: { name: string; attempt: number }[] }[] } | null
  archiveStatusOf: (project: string, pipeline: string, number: number, job: string, attempt: number) => ArchiveStatus | null
  logArchiveBacklog: (agent: string | null, offset: number) => ArchiveStatus[]
  markLogArchiveLost: (jobId: number, attempt: number, reason: string, actor: string) => ArchiveStatus | null
}

export interface ArtifactAdapterContext {
  options: { demo?: boolean }
  fixtures: ArtifactFixtures
  storage: BuildStorageState
  guard: (request: Request) => ReturnType<typeof jsonError> | null
  globalAdminGuard: (request: Request) => ReturnType<typeof jsonError> | null
  projectAdminGuard: (user: string, project: string) => ReturnType<typeof jsonError> | null
  sessionUser: (request: Request) => string | null
  isErrorFixture: (project: string) => boolean
  storageCandidate: typeof storageCandidate
  dynamicDetail: (project: string, pipeline: string, number: number) => { stages: { jobs: { name: string; attempt: number }[] }[] } | null
  dynamicArtifacts: (project: string, pipeline: string, number: number) => unknown[] | null
}

export function createBuildStorageState(options: { demo?: boolean }, demoBackend: ArtifactFixtures['demoS3Backend']): BuildStorageState {
  const effectiveStorage = { build_data_backend: options.demo ? 's3' : 'local', s3: options.demo ? { ...demoBackend, ca_path: null, credentials_configured: true } : null } as BuildStorageView
  return { effectiveStorage, savedStorage: structuredClone(effectiveStorage), savedCredentialsChanged: false }
}

function storageState(storage: BuildStorageState) {
  const pending_restart: string[] = []
  if (storage.savedStorage.build_data_backend !== storage.effectiveStorage.build_data_backend) pending_restart.push('build_data_backend')
  if (JSON.stringify(storage.savedStorage.s3) !== JSON.stringify(storage.effectiveStorage.s3) || storage.savedCredentialsChanged) pending_restart.push('s3')
  const connection = storage.effectiveStorage.s3
  return {
    configured: connection != null,
    ...(connection ? { config: { endpoint: connection.endpoint, region: connection.region, bucket: connection.bucket, prefix: connection.prefix, path_style: connection.path_style } } : {}),
    saved: storage.savedStorage,
    effective: storage.effectiveStorage,
    pending_restart,
    restart_required: pending_restart.length > 0,
  }
}

/** Artifact, build storage, consistency and log archive contract adapter. */
export function createArtifactHandlers(ctx: ArtifactAdapterContext) {
  const { options, fixtures, storage, guard, globalAdminGuard, projectAdminGuard, sessionUser, isErrorFixture, storageCandidate, dynamicDetail, dynamicArtifacts } = ctx
  return {
    artifactSets: http.get('/api/v1/projects/:name/pipelines/:pipeline/builds/:number/artifact-sets', async ({ request, params }) => {
      const denied = guard(request)
      if (denied != null) return denied
      const name = String(params.name); const pipeline = String(params.pipeline); const number = Number(params.number)
      await delay(120)
      if (isErrorFixture(name)) return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
      if (fixtures.buildSummaryAt(name, pipeline, number) == null) return jsonError(404, 'NOT_FOUND', '构建不存在')
      return HttpResponse.json({ items: fixtures.artifactSetsOf(name, pipeline, number) })
    }),

    artifactSetDelete: http.delete('/api/v1/projects/:name/pipelines/:pipeline/builds/:number/artifact-sets/:setId', async ({ request, params }) => {
      const denied = guard(request); if (denied != null) return denied
      const name = String(params.name); const pipeline = String(params.pipeline); const number = Number(params.number); const setId = Number(params.setId)
      const adminDenied = projectAdminGuard(sessionUser(request) ?? 'admin', name); if (adminDenied != null) return adminDenied
      await delay(120)
      const build = fixtures.buildSummaryAt(name, pipeline, number)
      if (build == null) return jsonError(404, 'NOT_FOUND', '构建不存在')
      if (build.status === 'queued' || build.status === 'running') return jsonError(409, 'CONFLICT', '构建运行中/排队中，不可删除产物集')
      if (!fixtures.deleteArtifactSet(name, pipeline, number, setId)) return jsonError(404, 'NOT_FOUND', '产物集不存在')
      const now = Date.now()
      return HttpResponse.json({ id: 1_000_000 + setId, project_id: fixtures.projectId(name), project_name: name, scope: 'set', state: 'queued', pipeline_name: pipeline, build_number: number, set_id: setId, attempts: 0, last_error: null, created_at: now, updated_at: now } satisfies DeletionJobResponse, { status: 202 })
    }),

    artifactSetFile: http.get('/api/v1/projects/:name/pipelines/:pipeline/builds/:number/artifact-sets/:setId/file', ({ request, params }) => {
      const denied = guard(request); if (denied != null) return denied
      const name = String(params.name); const pipeline = String(params.pipeline); const number = Number(params.number); const setId = Number(params.setId)
      const set = fixtures.artifactSetOf(name, pipeline, number, setId)
      if (set == null || set.set.state !== 'ready') return jsonError(404, 'NOT_FOUND', '产物集不存在')
      const path = new URL(request.url).searchParams.get('path'); const entry = set.entries.find((candidate) => candidate.path === path)
      if (entry == null || entry.kind !== 'file') return jsonError(404, 'NOT_FOUND', '产物文件不存在')
      if (entry.state !== 'ready') return jsonError(409, 'CONFLICT', '产物正文尚未就绪')
      const filename = entry.path.split('/').pop() ?? 'artifact.bin'
      return new HttpResponse(`demo artifact set ${setId}: ${entry.path}\n`, { status: 200, headers: { 'Content-Type': 'application/octet-stream', 'Content-Disposition': `attachment; filename="${filename}"` } })
    }),

    artifacts: http.get('/api/v1/projects/:name/pipelines/:pipeline/builds/:number/artifacts', async ({ request, params }) => {
      const denied = guard(request); if (denied != null) return denied
      const name = String(params.name); const pipeline = String(params.pipeline); const number = Number(params.number)
      await delay(120)
      if (isErrorFixture(name)) return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
      const dynamic = dynamicArtifacts(name, pipeline, number)
      if (dynamic != null) return HttpResponse.json({ items: dynamic })
      if (fixtures.buildSummaryAt(name, pipeline, number) == null) return jsonError(404, 'NOT_FOUND', '构建不存在')
      return HttpResponse.json({ items: fixtures.artifactsOf(name, pipeline, number) })
    }),

    artifactDownload: http.get('/api/v1/projects/:name/pipelines/:pipeline/builds/:number/artifacts/:artifact', ({ request, params }) => {
      const denied = guard(request); if (denied != null) return denied
      if (isErrorFixture(String(params.name))) return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
      return new HttpResponse(`mock artifact: ${String(params.artifact)}`, { status: 200, headers: { 'Content-Type': 'application/octet-stream', 'Content-Disposition': `attachment; filename="${String(params.artifact)}"` } })
    }),

    artifactDeletions: http.get('/api/v1/projects/:name/artifact-deletions', async ({ request, params }) => {
      const denied = guard(request); if (denied != null) return denied
      const name = String(params.name); await delay(120)
      if (isErrorFixture(name)) return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
      const deniedAdmin = projectAdminGuard(sessionUser(request) ?? 'admin', name); if (deniedAdmin != null) return deniedAdmin
      return HttpResponse.json({ items: fixtures.artifactDeletionJobsOf(name) })
    }),

    artifactDeletionRetry: http.post('/api/v1/projects/:name/artifact-deletions/:id/retry', async ({ request, params }) => {
      const denied = guard(request); if (denied != null) return denied
      const name = String(params.name); await delay(160)
      if (isErrorFixture(name)) return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
      const deniedAdmin = projectAdminGuard(sessionUser(request) ?? 'admin', name); if (deniedAdmin != null) return deniedAdmin
      const job = fixtures.retryArtifactDeletion(name, Number(params.id))
      if (job == null) return jsonError(404, 'NOT_FOUND', '删除任务不存在')
      return HttpResponse.json(job, { status: 202 })
    }),

    artifactRepository: http.get('/api/v1/artifact-repository', ({ request }) => {
      const denied = guard(request); if (denied != null) return denied
      if (!options.demo) return HttpResponse.json({ available: false, reason: 's3_unconfigured' })
      return HttpResponse.json({ available: true, backend: fixtures.demoS3Backend })
    }),
    artifactRepositoryItems: http.get('/api/v1/artifact-repository/artifacts', ({ request }) => {
      const denied = guard(request); if (denied != null) return denied
      if (!options.demo) return jsonError(409, 'CONFLICT', '未配置 S3 后端，制品库不可用')
      const parsedPage = parsePage(new URL(request.url))
      if (parsedPage.error) return parsedPage.error
      const { page, limit } = parsedPage.page!
      return HttpResponse.json({ items: [{ kind: 'set_entry', id: 1, name: 'app.tgz', set_name: 'release', path: 'dist/app.tgz', size: 4096, sha256: 'b'.repeat(64), executable: false, backend: 's3', availability: 'ready', created_at: Date.now() - 3600e3, source: { project: 'web-app', pipeline: 'release', build: 12, job: 'package', attempt: 1 }, download_url: '/api/v1/projects/web-app/pipelines/release/builds/12/artifact-sets/1/file?path=dist%2Fapp.tgz' }], total: 1, page, limit, legacy_local_count: 0 })
    }),
    storageConsistency: http.get('/api/v1/storage/consistency', ({ request }) => {
      const denied = guard(request) ?? globalAdminGuard(request); if (denied != null) return denied
      const query = new URL(request.url).searchParams
      if (query.get('_mock_error') === '1') return jsonError(500, 'INTERNAL', '存储一致性检查失败（mock 错误态演示）')
      const deepHash = query.get('deep_hash') === 'true'
      const report: ConsistencyReport = deepHash ? { checked_at: Date.now(), deep_hash: true, backend: 's3', findings: [{ kind: 'hash_mismatch', resource: 'artifact', backend: 's3', key: 'demo/release/12/package/app.tgz', expected_size: 4096, actual_size: 4096, detail: '对象哈希校验失败' }], backlog: { pending_uploads: 2, pending_multipart_uploads: 1, pending_deletions: 1, pending_archives: 1 }, errors: ['归档积压等待重试'] } : { checked_at: Date.now(), deep_hash: false, backend: 's3', findings: [], backlog: { pending_uploads: 0, pending_multipart_uploads: 0, pending_deletions: 0, pending_archives: 0 }, errors: [] }
      return HttpResponse.json(report)
    }),

    s3Config: http.get('/api/v1/config/s3', ({ request }) => {
      const denied = guard(request) ?? globalAdminGuard(request); if (denied != null) return denied
      return HttpResponse.json(storageState(storage))
    }),
    s3ConfigPut: http.put('/api/v1/config/s3', async ({ request }) => {
      const denied = guard(request) ?? globalAdminGuard(request); if (denied != null) return denied
      let body: unknown; try { body = await request.json() } catch { return jsonError(422, 'VALIDATION_FAILED', '构建存储配置校验失败') }
      const candidate = storageCandidate(body, storage.savedStorage)
      if (!candidate) return jsonError(422, 'VALIDATION_FAILED', '构建存储配置校验失败')
      if (storage.effectiveStorage.build_data_backend === 's3' && (['endpoint', 'region', 'bucket', 'prefix'] as const).some(field => candidate.view.s3?.[field] !== storage.effectiveStorage.s3?.[field])) return jsonError(409, 'CONFLICT', '当前 S3 快照仍可创建构建；请先保存本地共同后端并重启，再修改或清除 S3 身份')
      const changed = JSON.stringify(candidate.view) !== JSON.stringify(storage.savedStorage) || candidate.credentialsChanged
      const before = storage.savedStorage; storage.savedStorage = candidate.view; storage.savedCredentialsChanged = storage.savedStorage.s3 != null && (storage.savedCredentialsChanged || candidate.credentialsChanged)
      if (changed) fixtures.insertAudit(sessionUser(request) ?? 'admin', 'instance_settings_changed', null, { group: 'build_storage', before, after: storage.savedStorage, credentials_changed: candidate.credentialsChanged })
      return HttpResponse.json(storageState(storage))
    }),
    s3TestConnection: http.post('/api/v1/config/s3/test-connection', async ({ request }) => {
      const denied = guard(request) ?? globalAdminGuard(request); if (denied != null) return denied
      const body = await request.text()
      if (body.trim()) { let input: unknown; try { input = JSON.parse(body) } catch { return jsonError(422, 'VALIDATION_FAILED', '构建存储配置校验失败') }; if (!storageCandidate(input, storage.savedStorage)?.view.s3) return jsonError(422, 'VALIDATION_FAILED', '构建存储配置校验失败') }
      else if (!storage.effectiveStorage.s3) return jsonError(409, 'CONFLICT', '未配置 S3 后端，无法测试连接')
      return HttpResponse.json({ ok: true, checks: ['put', 'head', 'range_get', 'copy', 'multipart_upload', 'multipart_copy', 'delete'].map(op => ({ op, ok: true })) })
    }),

    logArchiveStatus: http.get('/api/v1/projects/:name/pipelines/:pipeline/builds/:number/jobs/:job/attempts/:attempt/logs/status', ({ request, params }) => {
      const denied = guard(request); if (denied != null) return denied
      const name = String(params.name); if (fixtures.projectRoleOf(sessionUser(request) ?? 'admin', name) == null) return jsonError(404, 'NOT_FOUND', '项目不存在')
      const pipeline = String(params.pipeline); const buildNumber = Number(params.number); const job = String(params.job); const attempt = Number(params.attempt)
      const detail = dynamicDetail(name, pipeline, buildNumber) ?? fixtures.buildDetailOf(name, pipeline, buildNumber)
      if (detail == null) return jsonError(404, 'NOT_FOUND', '构建不存在')
      if (!detail.stages.some(stage => stage.jobs.some(item => item.name === job && item.attempt === attempt))) return jsonError(404, 'NOT_FOUND', `任务 ${job}（attempt ${attempt}）不存在`)
      return HttpResponse.json(fixtures.archiveStatusOf(name, pipeline, buildNumber, job, attempt))
    }),
    logArchiveBacklog: http.get('/api/v1/log-archives', ({ request }) => {
      const denied = guard(request) ?? globalAdminGuard(request); if (denied != null) return denied
      const url = new URL(request.url); const parsedPage = parseOffsetPage(url)
      if (parsedPage.error) return parsedPage.error
      return HttpResponse.json(fixtures.logArchiveBacklog(url.searchParams.get('agent'), parsedPage.page!.offset))
    }),
    logArchiveMarkLost: http.post('/api/v1/log-archives/:jobId/:attempt/lost', async ({ request, params }) => {
      const denied = guard(request) ?? globalAdminGuard(request); if (denied != null) return denied
      const body = (await request.json()) as { reason?: unknown }; const reason = typeof body.reason === 'string' ? body.reason.trim() : ''
      if (reason === '' || new TextEncoder().encode(reason).byteLength > 2000) return validationError([], '必须填写丢失原因（最多 2000 字节）')
      const status = fixtures.markLogArchiveLost(Number(params.jobId), Number(params.attempt), reason, sessionUser(request) ?? 'admin')
      if (status == null) return jsonError(409, 'CONFLICT', '只有待归档日志可以标记永久丢失')
      return HttpResponse.json(status)
    }),
  }
}
