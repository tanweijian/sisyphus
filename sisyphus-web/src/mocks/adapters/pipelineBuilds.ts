import { http, HttpResponse, delay } from 'msw'
import type { BuildAcceptedResponse, BuildListResponse, BuildStatusDto } from '@/api/types'
import type { Pipeline as ModelPipelineDef } from '@/model/pipeline'
import { validatePipeline } from '@/model/validate'
import { jsonError, paginatePage, stableSortByUpdatedAt, stableSort, validationError } from '../policy'
import { mergedSummaries, mergedProjectSummaries, mergedBuildDetail } from '../buildComposition'
import { cancelBuild, dynamicBuild, dynamicDetail, removeBuild as removeDynamicBuild, rerunFromFailed, triggerBuild } from '../engine'

/** Only Pipeline/Build fixture capabilities; lifecycle remains in engine.ts. */
export type PipelineBuildFixtures = Pick<typeof import('../db'),
  | 'favoritesOf' | 'favoriteResponse' | 'latestBuildOf' | 'addFavorite' | 'removeFavorite'
  | 'projectRoleOf' | 'getPipelineDefinition' | 'savePipelineDefinition'
  | 'pipelineListItemsFor' | 'findPipeline' | 'STATS_WINDOW_DEFAULT' | 'pipelineStatsFrom'
  | 'cancelFixtureBuild' | 'buildSummaryAt' | 'deleteBuildRecord'
> & { projectExists: (project: string) => boolean }

interface PipelineBuildAdapterContext {
  fixtures: PipelineBuildFixtures
  guard: (request: Request) => ReturnType<typeof jsonError> | null
  sessionUser: (request: Request) => string | null
  projectAdminGuard: (user: string, project: string) => ReturnType<typeof jsonError> | null
  isErrorFixture: (project: string) => boolean
}

/** Pipeline definitions, favorites, statistics and Build HTTP contracts. */
export function createPipelineBuildHandlers(ctx: PipelineBuildAdapterContext) {
  const { fixtures, guard, sessionUser, projectAdminGuard, isErrorFixture } = ctx
  return {
    // ----- 收藏流水线（契约票 #104，W8 裁定；用户级，按会话用户归属）-----
    favoritesList: http.get('/api/v1/user/pipeline-favorites', async ({ request }) => {
      const denied = guard(request)
      if (denied != null) return denied
      await delay(150)
      const user = sessionUser(request) ?? 'admin'
      return HttpResponse.json(
        fixtures.favoritesOf(user).map((f) =>
          fixtures.favoriteResponse(
            f,
            fixtures.latestBuildOf(mergedSummaries(f.project, f.pipeline)),
          ),
        ),
      )
    }),

    favoriteAdd: http.put(
      '/api/v1/user/pipeline-favorites/:project/:pipeline',
      async ({ request, params }) => {
        const denied = guard(request)
        if (denied != null) return denied
        await delay(150)
        const user = sessionUser(request) ?? 'admin'
        const ok = fixtures.addFavorite(user, String(params.project), String(params.pipeline))
        if (!ok) return jsonError(404, 'NOT_FOUND', '流水线不存在')
        return new HttpResponse(null, { status: 204 })
      },
    ),

    favoriteRemove: http.delete(
      '/api/v1/user/pipeline-favorites/:project/:pipeline',
      async ({ request, params }) => {
        const denied = guard(request)
        if (denied != null) return denied
        await delay(150)
        const user = sessionUser(request) ?? 'admin'
        fixtures.removeFavorite(user, String(params.project), String(params.pipeline))
        return new HttpResponse(null, { status: 204 })
      },
    ),

    // ----- 项目详情 / 编辑 / 成员 / 用户目录 / SCM 凭据（票 #108；成员+凭据
    //       端点属后端 members.rs/scm.rs 既有 REST 面，编辑项目为契约先行——
    //       本票即契约冻结点，后端阶段照单实现）-----
    pipelineDefinition: http.get(
      '/api/v1/projects/:name/pipelines/:pipeline',
      async ({ request, params }) => {
        const denied = guard(request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        await delay(120)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        // viewer 档（server policy.rs 判定序列同形）：无成员角色与项目不存在同形 404。
        const user = sessionUser(request) ?? 'admin'
        if (fixtures.projectRoleOf(user, name) == null) {
          return jsonError(404, 'NOT_FOUND', '项目不存在')
        }
        const stored = fixtures.getPipelineDefinition(name, pipeline)
        if (stored == null) return jsonError(404, 'NOT_FOUND', '流水线不存在')
        return HttpResponse.json({
          definition: stored.definition,
          revision: stored.revision,
          operator: stored.operator,
          updated_at: stored.updated_at,
        })
      },
    ),

    // ----- Pipeline 定义保存（票 #109 编辑器闭环）：admin 档守卫 + model 校验
    // 422 整组透传 + overlay 持久化（保存→重载 revision 递增演示闭环）-----
    pipelineDefinitionSave: http.put(
      '/api/v1/projects/:name/pipelines/:pipeline',
      async ({ request, params }) => {
        const denied = guard(request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        await delay(200)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        const user = sessionUser(request) ?? 'admin'
        // admin 档守卫（server pipelines.rs RequireAdmin 同形）：无角色 404 同形
        // （不泄露存在性）/ 档位不足 403。
        const deniedAdmin = projectAdminGuard(user, name)
        if (deniedAdmin != null) return deniedAdmin
        // 形态错也是校验失败（server parse_body 同形：path="$"），不落 model 校验。
        const body = (await request.json()) as ModelPipelineDef
        if (
          body == null ||
          !Array.isArray(body.parameters) ||
          !Array.isArray(body.env) ||
          !Array.isArray(body.stages)
        ) {
          return validationError([{ path: '$', message: '请求体形态不符 model Pipeline' }])
        }
        // model 校验失败 422 整组透传（与前端本地校验同一 TS 端口——单一事实源，
        // server InvalidDefinition 同义；ValidationError 的 code 字段经
        // validationError 剥离，响应形态与 server ValidationIssue 同形）。
        const errors = validatePipeline(body)
        if (errors.length > 0) {
          return validationError(errors)
        }
        // 检查到写入之间不得 await：与服务端单条 INSERT 的原子首建同义。
        if (request.headers.get('If-None-Match')?.trim() === '*' && fixtures.getPipelineDefinition(name, pipeline) != null) {
          return jsonError(412, 'PRECONDITION_FAILED', `流水线 ${name}/${pipeline} 已存在`)
        }
        const stored = fixtures.savePipelineDefinition(name, pipeline, body, user)
        return HttpResponse.json({
          revision: stored.revision,
          operator: stored.operator,
          updated_at: stored.updated_at,
        })
      },
    ),

    // ----- 流水线清单（契约票 #105，P1 裁定：跨项目权威清单，替代前端探测）-----
    pipelinesList: http.get('/api/v1/pipelines', async ({ request }) => {
      const denied = guard(request)
      if (denied != null) return denied
      await delay(150)
      return HttpResponse.json(fixtures.pipelineListItemsFor(sessionUser(request) ?? 'admin'))
    }),

    // ----- 流水线统计（契约票 #102：fixture + 动态合并聚合，口径同构建列表）-----
    pipelineStats: http.get(
      '/api/v1/projects/:name/pipelines/:pipeline/stats',
      async ({ request, params }) => {
        const denied = guard(request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        await delay(120)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        if (fixtures.findPipeline(name, pipeline) == null) {
          return jsonError(404, 'NOT_FOUND', '流水线不存在')
        }
        const url = new URL(request.url)
        const rawWindow = url.searchParams.get('window')
        // 窗口钳制单点在 fixtures.pipelineStatsFrom（缺省/非数值 → 缺省 20；越界 → 边界）。
        const window =
          rawWindow != null && rawWindow !== '' ? Number(rawWindow) : fixtures.STATS_WINDOW_DEFAULT
        const all = mergedSummaries(name, pipeline)
        return HttpResponse.json(fixtures.pipelineStatsFrom(all, all.length, window))
      },
    ),

    // ----- 构建（后端 api/builds.rs，ADR-0006/0008/0013）-----
    projectBuildList: http.get('/api/v1/projects/:name/builds', async ({ request, params }) => {
      const denied = guard(request)
      if (denied != null) return denied
      const name = String(params.name)
      await delay(150)
      if (isErrorFixture(name)) {
        return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
      }
      if (!fixtures.projectExists(name) || fixtures.projectRoleOf(sessionUser(request) ?? 'admin', name) == null) {
        return jsonError(404, 'NOT_FOUND', '项目不存在')
      }
      const url = new URL(request.url)
      const statusParam = url.searchParams.get('status')
      const validStatuses: BuildStatusDto[] = ['queued', 'running', 'succeeded', 'failed', 'cancelled', 'timeout']
      if (statusParam != null && statusParam !== '' && !validStatuses.includes(statusParam as BuildStatusDto)) {
        return validationError([{ path: 'status', message: `未知状态：${statusParam}` }])
      }
      const pageRaw = Number(url.searchParams.get('page') ?? '1')
      const limitRaw = Number(url.searchParams.get('limit') ?? '20')
      if (!Number.isInteger(pageRaw) || pageRaw < 1 || !Number.isInteger(limitRaw) || limitRaw < 1 || limitRaw > 100) {
        return validationError([{ path: pageRaw < 1 ? 'page' : 'limit', message: '分页参数非法' }])
      }
      const pipeline = url.searchParams.get('pipeline')?.trim() || null
      const all = mergedProjectSummaries(name)
        .filter((summary) => pipeline == null || summary.pipeline_name === pipeline)
        .filter((summary) => statusParam == null || statusParam === '' || summary.status === statusParam)
      const sorted = stableSortByUpdatedAt(all, [
        (a, b) => b.pipeline_name.localeCompare(a.pipeline_name),
        (a, b) => b.number - a.number,
      ])
      const items = paginatePage(sorted, pageRaw, limitRaw)
      return HttpResponse.json({ items, total: sorted.length, page: pageRaw, limit: limitRaw } satisfies BuildListResponse)
    }),
    buildList: http.get(
      '/api/v1/projects/:name/pipelines/:pipeline/builds',
      async ({ request, params }) => {
        const denied = guard(request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        await delay(150)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        if (fixtures.findPipeline(name, pipeline) == null) {
          return jsonError(404, 'NOT_FOUND', '流水线不存在')
        }
        const url = new URL(request.url)
        const statusParam = url.searchParams.get('status')
        const status = (statusParam === '' || statusParam == null ? null : statusParam) as
          | BuildStatusDto
          | null
        const page = Math.max(1, Number(url.searchParams.get('page') ?? '1'))
        const limit = Math.min(200, Math.max(1, Number(url.searchParams.get('limit') ?? '20')))

        const all = mergedSummaries(name, pipeline)
          .filter((s) => status == null || s.status === status)
        const sorted = stableSort(all, (a, b) => b.number - a.number)
        const items = paginatePage(sorted, page, limit)
        return HttpResponse.json({
          items,
          total: sorted.length,
          page,
          limit,
        } satisfies BuildListResponse)
      },
    ),

    buildDetail: http.get(
      '/api/v1/projects/:name/pipelines/:pipeline/builds/:number',
      async ({ request, params }) => {
        const denied = guard(request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        const number = Number(params.number)
        await delay(120)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        const detail = mergedBuildDetail(name, pipeline, number)
        if (detail == null) return jsonError(404, 'NOT_FOUND', '构建不存在')
        return HttpResponse.json(detail)
      },
    ),

    trigger: http.post(
      '/api/v1/projects/:name/pipelines/:pipeline/builds',
      async ({ request, params }) => {
        const denied = guard(request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        await delay(250)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        const body = (await request.json().catch(() => ({}))) as {
          params?: Record<string, string>
        }
        const accepted = triggerBuild(name, pipeline, {
          params: body.params,
          triggerBy: sessionUser(request) ?? 'admin',
        })
        if (accepted == null) return jsonError(404, 'NOT_FOUND', '流水线不存在')
        return HttpResponse.json(accepted, { status: 202 })
      },
    ),

    cancel: http.post(
      '/api/v1/projects/:name/pipelines/:pipeline/builds/:number/cancel',
      async ({ request, params }) => {
        const denied = guard(request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        const number = Number(params.number)
        await delay(200)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        // 动态构建：排队/运行置 cancelled（活跃日志流推 job_end 终态关流）；
        // fixture 构建：queued/running 迁移 cancelled 终态，终态幂等 202。
        const dyn = cancelBuild(name, pipeline, number)
        if (dyn != null) return HttpResponse.json(dyn, { status: 202 })
        const summary = fixtures.cancelFixtureBuild(name, pipeline, number)
        if (summary == null) return jsonError(404, 'NOT_FOUND', '构建不存在')
        return HttpResponse.json(
          {
            number: summary.number,
            build_id: summary.number,
            attempt: summary.attempt,
            status: summary.status,
          } satisfies BuildAcceptedResponse,
          { status: 202 },
        )
      },
    ),

    rerun: http.post(
      '/api/v1/projects/:name/pipelines/:pipeline/builds/:number/rerun',
      async ({ request, params }) => {
        const denied = guard(request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        const number = Number(params.number)
        await delay(250)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        const body = (await request.json().catch(() => ({}))) as { mode?: string }
        if (body.mode === 'from_failed') {
          const current = dynamicBuild(name, pipeline, number) ?? fixtures.buildSummaryAt(name, pipeline, number)
          const status = current?.status ?? null
          if (status !== 'failed') {
            return jsonError(409, 'CONFLICT', '仅失败终态可从失败任务重跑')
          }
          const accepted = rerunFromFailed(name, pipeline, number, sessionUser(request) ?? 'admin')
          if (accepted == null) return jsonError(404, 'NOT_FOUND', '构建不存在')
          return HttpResponse.json(accepted, { status: 202 })
        }
        // from_scratch：从头重跑 = 新号触发。
        const accepted = triggerBuild(name, pipeline, { triggerBy: sessionUser(request) ?? 'admin' })
        if (accepted == null) return jsonError(404, 'NOT_FOUND', '流水线不存在')
        return HttpResponse.json(accepted, { status: 202 })
      },
    ),

    removeBuild: http.delete(
      '/api/v1/projects/:name/pipelines/:pipeline/builds/:number',
      async ({ request, params }) => {
        const denied = guard(request)
        if (denied != null) return denied
        const name = String(params.name)
        const pipeline = String(params.pipeline)
        const number = Number(params.number)
        await delay(200)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        const live = dynamicDetail(name, pipeline, number)
        if (live != null && (live.status === 'queued' || live.status === 'running')) {
          return jsonError(409, 'CONFLICT', '运行中/排队的构建不可删除')
        }
        const removed =
          fixtures.deleteBuildRecord(name, pipeline, number) ||
          dynamicBuild(name, pipeline, number) != null
        if (!removed) return jsonError(404, 'NOT_FOUND', '构建不存在')
        removeDynamicBuild(name, pipeline, number)
        // 成功 204：该构建的日志与产物全删、列表/详情/产物随之不可见
        // （fixture 记录保留在源数据，mock 可见面摘除——ADR-0013 语义）。
        return new HttpResponse(null, { status: 204 })
      },
    ),

  }
}
