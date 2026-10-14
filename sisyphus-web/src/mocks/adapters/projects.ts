import { http, HttpResponse, delay } from 'msw'
import type { CreateProjectRequest, DeletionJobResponse, MemberAssignment, MemberResponse, ProjectResponse, ScmBranchesRequest, ScmProbeRequest, UpdateProjectRequest } from '@/api/types'
import { jsonError, scmValidationError, validationError } from '../policy'

export interface ProjectFixtures { listProjects: () => readonly ProjectResponse[]; appendProject: (project: ProjectResponse) => void; findProject: (name: string) => ProjectResponse | undefined; projectRoleOf: (user: string, name: string) => string | null; pipelineCountOf: (name: string) => number; pipelinesForProject: (name: string) => readonly { name: string }[]; enqueueProjectDeletion: (name: string) => DeletionJobResponse | null; listProjectDeletionsAndAdvance: () => readonly DeletionJobResponse[]; retryProjectDeletion: (id: number) => DeletionJobResponse | null; membersOf: (name: string) => readonly MemberResponse[]; unknownMemberOf: (body: MemberAssignment[]) => string | null; replaceMembersOf: (name: string, body: MemberAssignment[]) => readonly MemberResponse[]; isAnyProjectAdmin: (user: string) => boolean; listUsers: () => readonly { id: number; username: string }[]; mulberry32: (seed: number) => () => number; updateProject: (name: string, patch: UpdateProjectRequest) => ProjectResponse | null }
export interface ProjectAdapterContext { fixtures: ProjectFixtures; sessionUser: (request: Request) => string | null; guard: (request: Request) => ReturnType<typeof jsonError> | null; jsonError: typeof jsonError; validationError: typeof validationError; globalAdminGuard: (request: Request) => ReturnType<typeof jsonError> | null; projectAdminGuard: (user: string, name: string) => ReturnType<typeof jsonError> | null; isErrorFixture: (name: string) => boolean; mergedSummaries: (project: string, pipeline: string) => import('@/api/types').BuildSummaryResponse[] }

function scmProbeFailure(ctx: ProjectAdapterContext, url: string, username?: string | null, password?: string | null): ReturnType<typeof jsonError> | null { if (url.includes('private') && Boolean(username?.trim() || password)) return ctx.jsonError(422, 'SCM_PROBE_FAILED', '认证失败：凭据或权限不足，请检查 SCM 凭据与仓库访问权限'); if (url.includes('missing') || url.includes('fail')) return ctx.jsonError(422, 'SCM_PROBE_FAILED', '仓库不存在或不可达，请检查仓库 URL'); return null }
function scmHead(scmType: string | undefined, url: string): string | null { if (scmType === 'none' || url.includes('empty')) return null; if (scmType === 'svn') return '42'; return 'abc123deadbeef' }
function scmBranches(url: string) { if (url.includes('empty')) return { branches: [], default_branch: null }; return { branches: [{ name: 'main', head: 'abc123deadbeef' }, { name: 'dev', head: 'def456' }], default_branch: 'main' } }

export function createProjectHandlers(ctx: ProjectAdapterContext) {
  const { fixtures, sessionUser, guard, jsonError, validationError, globalAdminGuard, projectAdminGuard, isErrorFixture } = ctx
  return {
    projectsList: http.get('/api/v1/projects', async ({ request }) => {
      const denied = guard(request)
      if (denied != null) return denied
      await delay(150)
      const permission = new URL(request.url).searchParams.get('permission')
      if (permission != null && permission !== 'admin') {
        return validationError([{ path: 'permission', message: 'permission 只支持 admin' }])
      }
      const user = sessionUser(request) ?? 'admin'
      return HttpResponse.json(fixtures.listProjects().filter(project => {
        const role = fixtures.projectRoleOf(user, project.name)
        return permission === 'admin' ? role === 'admin' : role != null
      }).map(project => ({
        ...project,
        pipeline_count: fixtures.pipelineCountOf(project.name),
      })).sort((a, b) => a.name < b.name ? -1 : a.name > b.name ? 1 : 0))
    }),

    projectCreate: http.post('/api/v1/projects', async ({ request }) => {
      const denied = guard(request)
      if (denied != null) return denied
      await delay(250)
      const body = (await request.json()) as CreateProjectRequest
      if (body.scm_type !== 'none' && body.scm_url.trim() === '') {
        return validationError([{ path: 'scm_url', message: '仓库 URL 不能为空' }])
      }
      if (body.scm_type === 'none' && body.default_branch != null) {
        return validationError([{ path: 'default_branch', message: '该项目类型无分支概念，不支持默认分支' }])
      }
      const project: ProjectResponse = {
        id: fixtures.listProjects().length + 1,
        name: body.name,
        scm_type: body.scm_type,
        scm_url: body.scm_url,
        default_branch: body.default_branch ?? null,
        created_at: Date.now(),
        updated_at: Date.now(),
        pipeline_count: 0,
      }
      fixtures.appendProject(project)
      return HttpResponse.json(project, { status: 201 })
    }),

    // ----- 创建期 SCM 探测（后端 api/scm.rs，票 #138）-----
    // 测试连接和默认分支预填都必须由 demo 的 MSW 闭环承接；请求体中的
    // ad-hoc 凭据只用于选择 fixture，绝不回显到响应或错误消息。
    scmProbe: http.post('/api/v1/projects/scm-probe', async ({ request }) => {
      const denied = guard(request)
      if (denied != null) return denied
      const globalDenied = globalAdminGuard(request)
      if (globalDenied != null) return globalDenied
      await delay(180)
      const body = (await request.json()) as ScmProbeRequest
      if (body.scm_type !== 'none' && body.scm_url.trim() === '') {
        return scmValidationError([{ path: 'scm_url', message: '仓库 URL 不能为空' }])
      }
      const failed = scmProbeFailure(ctx, body.scm_url, body.username, body.password)
      if (failed != null) return failed
      return HttpResponse.json({ head: scmHead(body.scm_type, body.scm_url) })
    }),

    scmBranches: http.post('/api/v1/projects/scm-branches', async ({ request }) => {
      const denied = guard(request)
      if (denied != null) return denied
      const globalDenied = globalAdminGuard(request)
      if (globalDenied != null) return globalDenied
      await delay(180)
      const body = (await request.json()) as ScmBranchesRequest
      if (body.scm_url.trim() === '') {
        return scmValidationError([{ path: 'scm_url', message: '仓库 URL 不能为空' }])
      }
      const failed = scmProbeFailure(ctx, body.scm_url, body.username, body.password)
      if (failed != null) return failed
      return HttpResponse.json(scmBranches(body.scm_url))
    }),

    // ----- 概览（后端 api/overview.rs，ADR-0019）-----
    projectGet: http.get('/api/v1/projects/:name', async ({ request, params }) => {
      const denied = guard(request)
      if (denied != null) return denied
      const name = String(params.name)
      await delay(150)
      if (isErrorFixture(name)) {
        return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
      }
      const user = sessionUser(request) ?? 'admin'
      const role = fixtures.projectRoleOf(user, name)
      const p = fixtures.findProject(name)
      // 无角色与不存在同形 404（B2b-T5：不暴露存在性）。
      if (p == null || role == null) return jsonError(404, 'NOT_FOUND', '项目不存在')
      return HttpResponse.json({ ...p, effective_role: role })
    }),

    // 编辑项目（契约先行）：PATCH 语义 + create 同规则校验（svn 无分支；
    //  scm_url 提交即整段替换、非空）。项目 admin 档守卫见 projectAdminGuard。
    projectPatch: http.patch('/api/v1/projects/:name', async ({ request, params }) => {
      const denied = guard(request)
      if (denied != null) return denied
      const name = String(params.name)
      await delay(250)
      if (isErrorFixture(name)) {
        return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
      }
      const user = sessionUser(request) ?? 'admin'
      const deniedAdmin = projectAdminGuard(user, name)
      if (deniedAdmin != null) return deniedAdmin
      const body = (await request.json()) as UpdateProjectRequest
      const current = fixtures.findProject(name)
      const issues: { path: string; message: string }[] = []
      if (body.scm_url != null && body.scm_url.trim() === '') {
        issues.push({ path: 'scm_url', message: '仓库 URL 不能为空' })
      }
      if (current?.scm_type === 'svn' && body.default_branch != null) {
        issues.push({ path: 'default_branch', message: 'svn 项目无分支概念，不支持默认分支' })
      }
      if (issues.length > 0) return validationError(issues)
      const updated = fixtures.updateProject(name, {
        scm_url: body.scm_url?.trim(),
        default_branch: body.default_branch,
      })
      return HttpResponse.json(updated)
    }),

    projectRemove: http.delete('/api/v1/projects/:name', async ({ request, params }) => {
      const denied = guard(request)
      if (denied != null) return denied
      const deniedAdmin = globalAdminGuard(request)
      if (deniedAdmin != null) return deniedAdmin
      const name = String(params.name)
      await delay(200)
      const project = fixtures.findProject(name)
      if (project == null) return jsonError(404, 'NOT_FOUND', `项目 ${name} 不存在`)
      const hasLiveBuild = fixtures.pipelinesForProject(name)
        .some((pipeline) => ctx.mergedSummaries(name, pipeline.name)
          .some((build) => build.status === 'queued' || build.status === 'running'))
      if (hasLiveBuild) {
        return jsonError(409, 'CONFLICT', '项目仍有排队或运行中的构建')
      }
      const job = fixtures.enqueueProjectDeletion(name)
      if (job == null) return jsonError(404, 'NOT_FOUND', `项目 ${name} 不存在`)
      return HttpResponse.json(job, { status: 202 })
    }),

    projectDeletionsList: http.get('/api/v1/project-deletions', async ({ request }) => {
      const denied = guard(request)
      if (denied != null) return denied
      const deniedAdmin = globalAdminGuard(request)
      if (deniedAdmin != null) return deniedAdmin
      await delay(150)
      return HttpResponse.json({ items: fixtures.listProjectDeletionsAndAdvance() })
    }),

    projectDeletionRetry: http.post('/api/v1/project-deletions/:id/retry', async ({ request, params }) => {
      const denied = guard(request)
      if (denied != null) return denied
      const deniedAdmin = globalAdminGuard(request)
      if (deniedAdmin != null) return deniedAdmin
      await delay(150)
      const job = fixtures.retryProjectDeletion(Number(params.id))
      if (job == null) return jsonError(404, 'NOT_FOUND', '项目删除任务不存在')
      return HttpResponse.json(job, { status: 202 })
    }),

    projectMembersList: http.get('/api/v1/projects/:name/members', async ({ request, params }) => {
      const denied = guard(request)
      if (denied != null) return denied
      const name = String(params.name)
      await delay(150)
      if (isErrorFixture(name)) {
        return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
      }
      const user = sessionUser(request) ?? 'admin'
      const deniedAdmin = projectAdminGuard(user, name)
      if (deniedAdmin != null) return deniedAdmin
      return HttpResponse.json(fixtures.membersOf(name))
    }),

    projectMembersReplace: http.put('/api/v1/projects/:name/members', async ({ request, params }) => {
      const denied = guard(request)
      if (denied != null) return denied
      const name = String(params.name)
      await delay(250)
      if (isErrorFixture(name)) {
        return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
      }
      const user = sessionUser(request) ?? 'admin'
      const deniedAdmin = projectAdminGuard(user, name)
      if (deniedAdmin != null) return deniedAdmin
      const body = (await request.json()) as MemberAssignment[]
      // server members.rs:156 同义——整组替换含不存在用户即 400。
      const unknown = fixtures.unknownMemberOf(body)
      if (unknown != null) {
        return jsonError(400, 'BAD_REQUEST', `用户不存在：${unknown}`)
      }
      return HttpResponse.json(fixtures.replaceMembersOf(name, body))
    }),

    usersDirectory: http.get('/api/v1/users/directory', async ({ request }) => {
      const denied = guard(request)
      if (denied != null) return denied
      await delay(120)
      const user = sessionUser(request) ?? 'admin'
      // server users.rs directory：全局 admin 或任一项目 admin，其余 403。
      if (!fixtures.isAnyProjectAdmin(user)) {
        return jsonError(403, 'FORBIDDEN', '用户目录仅项目或全局管理员可读（成员分配用）')
      }
      return HttpResponse.json(fixtures.listUsers())
    }),

    projectScmCredential: http.put(
      '/api/v1/projects/:name/scm-credential',
      async ({ request, params }) => {
        const denied = guard(request)
        if (denied != null) return denied
        const name = String(params.name)
        await delay(200)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        const user = sessionUser(request) ?? 'admin'
        const deniedAdmin = projectAdminGuard(user, name)
        if (deniedAdmin != null) return deniedAdmin
        // 204 空体（凭据任何端点不回显，ADR-0015/0016）。
        return new HttpResponse(null, { status: 204 })
      },
    ),

    projectTestConnection: http.post(
      '/api/v1/projects/:name/test-connection',
      async ({ request, params }) => {
        const denied = guard(request)
        if (denied != null) return denied
        const name = String(params.name)
        await delay(300)
        if (isErrorFixture(name)) {
          return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
        }
        const user = sessionUser(request) ?? 'admin'
        const deniedAdmin = projectAdminGuard(user, name)
        if (deniedAdmin != null) return deniedAdmin
        // 确定性 head（按项目名散列）：页面徽章「连接成功，当前 head：…」可演示。
        const rng = fixtures.mulberry32([...name].reduce((s, c) => s + c.charCodeAt(0), 0))
        const head = Array.from({ length: 12 }, () => '0123456789abcdef'[Math.floor(rng() * 16)]).join('')
        return HttpResponse.json({ head })
      },
    ),

  }
}
