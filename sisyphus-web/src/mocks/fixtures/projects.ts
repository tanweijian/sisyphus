import type { DeletionJobResponse, MemberAssignment, MemberResponse, MemberRoleDto, ProjectResponse, UpdateProjectRequest } from '@/api/types'

import { NOW } from './shared'
import { collectionReset } from './reset'
import { findUser } from './users'

function project(
  id: number,
  name: string,
  url: string,
  scmType: 'git' | 'svn' | 'none' = 'git',
): ProjectResponse {
  return {
    id,
    name,
    scm_type: scmType,
    scm_url: url,
    default_branch: scmType === 'git' ? 'main' : null,
    created_at: NOW - 90 * 86400e3,
    updated_at: NOW - 3 * 86400e3,
    pipeline_count: 0,
  }
}

const PROJECTS: ProjectResponse[] = [
  project(1, 'web-app', 'https://github.com/acme/web-app.git'),
  project(2, 'api-gateway', 'https://github.com/acme/api-gateway.git'),
  project(3, 'cli-tool', 'https://github.com/acme/cli-tool.git'),
  project(4, 'mobile-app', 'https://github.com/acme/mobile-app.git'),
  project(5, 'infra-terraform', 'https://github.com/acme/infra-terraform.git'),
  project(6, 'sdk-python', 'https://github.com/acme/sdk-python.git'),
  project(7, 'data-pipeline', 'https://github.com/acme/data-pipeline.git'),
  project(8, 'docs-site', 'https://github.com/acme/docs-site.git'),
  project(9, 'android-sdk', 'https://github.com/acme/android-sdk.git'),
  project(10, 'empty-repo', 'https://github.com/acme/empty-repo.git'),
  // 错误态演示项目：其全部端点在 handlers 层固定返回 500（见 handlers.ts）。
  project(11, 'error-demo', 'https://github.com/acme/error-demo.git'),
  // 空态演示项目：无任何流水线（首装后刚建的项目——项目详情「建立第一条
  // 流水线」引导与此前的流水线/构建全空态源）。
  project(12, 'fresh-project', 'https://github.com/acme/fresh-project.git'),
  // svn 项目（无分支概念）：PATCH 校验「svn 不支持默认分支」与列表 svn 徽章
  // 的演示源；无成员分配（项目详情对非全局 admin 404 同形）。
  project(13, 'svn-hooks', 'https://svn.acme/hooks/trunk', 'svn'),
  // 项目清理失败态演示：首次清理失败，显式重试后完成（票 #139）。
  project(14, 'deletion-failure-demo', '', 'none'),
]

// ---------------------------------------------------------------------------
// 项目异步删除（票 #139）：冻结即从 PROJECTS 可见面摘除，任务快照独立保留。
// ---------------------------------------------------------------------------

// 演示模式预置四条已冻结项目的清理记录；不占用可见项目列表，也不影响真实 API。
// 刷新时 queued/running 仍按下方队列规则推进，failed 可手动重试。
const PROJECT_DELETIONS: DeletionJobResponse[] = (
  [
    { id: 900, project_id: 900, project_name: 'demo-cleanup-queued', state: 'queued', attempts: 0, last_error: null },
    { id: 901, project_id: 901, project_name: 'demo-cleanup-running', state: 'running', attempts: 1, last_error: null },
    { id: 902, project_id: 902, project_name: 'demo-cleanup-failed', state: 'failed', attempts: 1, last_error: '对象存储删除失败（演示数据）' },
    { id: 903, project_id: 903, project_name: 'demo-cleanup-completed', state: 'completed', attempts: 1, last_error: null },
  ] as const
).map((item, index) => ({
  ...item,
  scope: 'project' as const,
  pipeline_name: null,
  build_number: null,
  set_id: null,
  created_at: NOW - (index + 1) * 3600e3,
  updated_at: NOW - (index + 1) * 1800e3,
}))
const PROJECT_DELETION_FAIL_ONCE = new Set<number>()
let nextProjectDeletionId = 1_000

/** 冻结项目并创建 queued 清理任务；null 表示项目不存在或已被冻结。 */
export function enqueueProjectDeletion(name: string): DeletionJobResponse | null {
  const index = PROJECTS.findIndex((project) => project.name === name)
  if (index < 0) return null
  const project = PROJECTS[index] as ProjectResponse
  const now = Date.now()
  const job: DeletionJobResponse = {
    id: nextProjectDeletionId++,
    project_id: project.id,
    project_name: project.name,
    scope: 'project',
    state: 'queued',
    pipeline_name: null,
    build_number: null,
    set_id: null,
    attempts: 0,
    last_error: null,
    created_at: now,
    updated_at: now,
  }
  PROJECTS.splice(index, 1)
  PROJECT_DELETIONS.unshift(job)
  if (project.name === 'deletion-failure-demo') PROJECT_DELETION_FAIL_ONCE.add(job.id)
  return { ...job }
}

/** 读取全局项目清理队列，并为下一次刷新推进确定性演示状态。 */
export function listProjectDeletionsAndAdvance(): DeletionJobResponse[] {
  const current = PROJECT_DELETIONS.map((job) => ({ ...job }))
  const now = Date.now()
  for (const job of PROJECT_DELETIONS) {
    if (job.state === 'queued') {
      job.state = 'running'
      job.attempts += 1
      job.updated_at = now
    } else if (job.state === 'running') {
      if (PROJECT_DELETION_FAIL_ONCE.has(job.id) && job.attempts === 1) {
        job.state = 'failed'
        job.last_error = 'object delete denied（demo fixture）'
      } else {
        job.state = 'completed'
        job.last_error = null
      }
      job.updated_at = now
    }
  }
  return current
}

/** 将失败的项目清理重新排队；其它状态幂等返回，null 表示未知任务。 */
export function retryProjectDeletion(id: number): DeletionJobResponse | null {
  const job = PROJECT_DELETIONS.find((item) => item.id === id)
  if (job == null) return null
  if (job.state === 'failed') {
    job.state = 'queued'
    job.last_error = null
    job.updated_at = Date.now()
  }
  return { ...job }
}

// ---------------------------------------------------------------------------
// 项目成员 / 角色分配（票 #108 项目详情成员卡；ADR-0014 项目级三档角色）。
// 全局 admin 隐含全部项目的项目 admin（不进显式清单——与后端 members 表
// 语义一致：清单只记显式分配）。
// ---------------------------------------------------------------------------

const PROJECT_MEMBERS = new Map<string, MemberResponse[]>([
  [
    'web-app',
    [
      { user_id: 2, username: 'alice', role: 'admin' },
      { user_id: 3, username: 'bob', role: 'viewer' },
    ],
  ],
  [
    'api-gateway',
    [
      { user_id: 2, username: 'alice', role: 'admin' },
      { user_id: 3, username: 'bob', role: 'runner' },
    ],
  ],
  ['cli-tool', [{ user_id: 3, username: 'bob', role: 'runner' }]],
])

/** 某用户在项目内的角色档；全局 admin 隐含 'admin'（server get_one 同形）。 */
export function projectRoleOf(username: string, project: string): MemberRoleDto | null {
  const user = findUser(username)
  if (user?.is_admin) return 'admin'
  return PROJECT_MEMBERS.get(project)?.find((m) => m.username === username)?.role ?? null
}

/** 用户目录可读判定（server users.rs directory：全局 admin 或任一项目 admin）。 */
export function isAnyProjectAdmin(username: string): boolean {
  const user = findUser(username)
  if (user?.is_admin) return true
  return [...PROJECT_MEMBERS.values()].some((rows) =>
    rows.some((m) => m.username === username && m.role === 'admin'),
  )
}

/** 项目成员清单（整组替换语义：PUT body 即完整状态，未列入者移除）。 */
export function membersOf(project: string): MemberResponse[] {
  return PROJECT_MEMBERS.get(project) ?? []
}

/** 未知的分配项用户名（members.rs:156 同义——服务端以 400 拒绝整组替换
 *  含不存在的用户）。返回 null 即全量已知。 */
export function unknownMemberOf(assignments: MemberAssignment[]): string | null {
  for (const a of assignments) {
    if (!findUser(a.username)) return a.username
  }
  return null
}

/** 整组替换项目成员（username → user_id 由 USERS 解析）。 */
export function replaceMembersOf(project: string, assignments: MemberAssignment[]): MemberResponse[] {
  const rows: MemberResponse[] = assignments.map((a) => ({
    user_id: findUser(a.username)?.id ?? 0,
    username: a.username,
    role: a.role,
  }))
  PROJECT_MEMBERS.set(project, rows)
  return rows
}

/** 编辑项目（契约先行，票 #108，PATCH 语义：字段缺省不动）。返回 null = 不存在。 */
export function updateProject(name: string, patch: UpdateProjectRequest): ProjectResponse | null {
  const p = PROJECTS.find((x) => x.name === name)
  if (p == null) return null
  if (patch.scm_url != null) p.scm_url = patch.scm_url
  if (patch.default_branch !== undefined) p.default_branch = patch.default_branch
  p.updated_at = Date.now()
  return p
}

// ---------------------------------------------------------------------------
// 机密（spec #110，ADR-0015）：项目域 fixture，值形态不存在——SECRETS 只记
// 名（与后端 secret repo 的加密落库对齐：值只在写入路径出现，任何 fixture
// 都不造值，纪律「只记名不记值」在 mock 层同样成立）。error-demo 项目的
// 机密端点在 handlers 层 500（同其余端点）；fresh-project 无机密（空态）。
// 审计闭环：写/删机密的 handler 同步落 AUDIT 条目（audit 语义演示同源）。
// ---------------------------------------------------------------------------

/** 项目名 → 机密名清单（按名排序在 listSecretsOf 收口；无值形态）。 */
const SECRETS = new Map<string, string[]>([
  [
    'web-app',
    ['DEPLOY_KEY', 'NPM_TOKEN', 'SSH_HOST_KEY'],
  ],
  ['api-gateway', ['DOCKERHUB_TOKEN']],
  ['error-demo', ['WILL_500']],
])

/** 某项目的机密名清单（按名排序；值形态不存在）。 */
export function listSecretsOf(project: string): string[] {
  return [...(SECRETS.get(project) ?? [])].sort()
}

/** 写/覆写机密（同名即覆写）。返回 existed = 是否覆写（审计事件分流）。
 *  值参数在此处即被丢弃——mock 层只记名不记值（ADR-0015 纪律同源）。 */
export function upsertSecret(project: string, name: string): boolean {
  const list = SECRETS.get(project) ?? []
  const existed = list.includes(name)
  if (!existed) {
    list.push(name)
    SECRETS.set(project, list)
  }
  return existed
}

/** 删除机密。返回是否确有删除（无此名 false → handler 404）。 */
export function deleteSecret(project: string, name: string): boolean {
  const list = SECRETS.get(project) ?? []
  const existed = list.includes(name)
  if (existed) {
    SECRETS.set(
      project,
      list.filter((n) => n !== name),
    )
  }
  return existed
}

export function listProjects(): readonly ProjectResponse[] { return PROJECTS }
export function findProject(name: string) { return PROJECTS.find(project => project.name === name) }
export function appendProject(project: ProjectResponse) { PROJECTS.push(project) }

const resetProjects = collectionReset(PROJECTS)
const resetDeletions = collectionReset(PROJECT_DELETIONS)
const resetMembers = collectionReset(PROJECT_MEMBERS)
const resetSecrets = collectionReset(SECRETS)
export function resetProjectFixtures() {
  resetProjects()
  resetDeletions()
  resetMembers()
  resetSecrets()
  PROJECT_DELETION_FAIL_ONCE.clear()
  nextProjectDeletionId = 1_000
}
