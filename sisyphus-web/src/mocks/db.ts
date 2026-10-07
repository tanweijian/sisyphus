import { runtimeDefaults, runtimeFields } from '@/api/runtimePolicy'
import { artifactTransferFields, defaultArtifactTransferLimits } from '@/utils/artifactTransferSettings'
// MSW 契约 mock 数据源（ADR-0024，票 #101）：fixture 即开发数据也是测试数据。
//
// - 规模接近真实：11 个项目、20+ 条流水线、200+ 条覆盖全状态矩阵的构建
//   （succeeded/failed/cancelled/timeout/queued/running，含 attempt>1 与
//   cron/poll/manual 三触发源）、7 台多状态 Agent（在线/离线/停用/排空/
//   不兼容/升级中）。全量确定性生成（种子随机），模块加载时构建一次。
// - 空态/错误态钩子：`empty-repo` 项目两条流水线零构建（空列表）；
//   `docs-site/release` 同理；`error-demo` 项目的端点一律 500（handlers.ts
//   拦截，演示整页报错/重试）；概览端点支持 `?_mock_error=1` 返回 500。
// - 动态构建（触发/重跑）由 `engine.ts` 管理，与 fixture 在 handlers 层合并。

import type {
  AgentResponse,
  InstanceSettings,
  InstanceSettingsUpdate,
  RuntimePolicy,
  InstanceSettingsResponse,
  ArtifactTransferLimits,
  ArtifactTransferSettingsResponse,
  ArchiveStatus,
  ArtifactResponse,
  ArtifactSetsResponse,
  AuditEventDto,
  BuildStatusDto,
  BuildSummaryResponse,
  CacheEntry,
  DeletionJobResponse,
  FavoriteLatestBuildDto,
  JobStatusDto,
  MemberAssignment,
  MemberResponse,
  MemberRoleDto,
  ModelParameterDecl,
  OverviewSnapshotResponse,
  PipelineFavoriteResponse,
  PipelineListResponse,
  PipelineStatsResponse,
  ProjectResponse,
  RecentBuildDto,
  TriggerSourceDto,
  UpdateProjectRequest,
  UpgradePackageResponse,
  UserResponse,
  VersionDto,
  WorkspaceEntry,
} from '@/api/types'
import type { LogStreamEvent } from '@/api/sse'
import type { Job as ModelJob, Pipeline as ModelPipelineDef } from '@/model/pipeline'

/** 种子随机（mulberry32）：全量 fixture 确定性可复现。 */
export function mulberry32(seed: number): () => number {
  let a = seed >>> 0
  return () => {
    a |= 0
    a = (a + 0x6d2b79f5) | 0
    let t = Math.imul(a ^ (a >>> 15), 1 | a)
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}

/** fixture 时间基线（模块加载时刻；列表按相对时间展示，无需绝对对齐）。 */
const NOW = Date.now()

/** demo 制品库共用的脱敏 S3 后端 fixture（浏览器演示与页面测试同源）。 */
export const DEMO_S3_BACKEND = {
  endpoint: 'https://s3.demo.invalid',
  region: 'demo',
  bucket: 'sisyphus-demo',
  prefix: 'artifacts',
  path_style: true,
} as const

// ---------------------------------------------------------------------------
// 用户（登录 mock：admin/admin123、alice/alice123、bob/bob123）
// ---------------------------------------------------------------------------

/** 用户行（含 mock 登录用的明文密码；UserResponse 映射永不带 password）。 */
export interface FixtureUser {
  id: number
  username: string
  password: string
  is_admin: boolean
  disabled: boolean
  created_at: number
  updated_at: number
}

export const USERS: FixtureUser[] = [
  { id: 1, username: 'admin', password: 'admin123', is_admin: true, disabled: false, created_at: NOW - 120 * 86400e3, updated_at: NOW - 3 * 86400e3 },
  { id: 2, username: 'alice', password: 'alice123', is_admin: false, disabled: false, created_at: NOW - 90 * 86400e3, updated_at: NOW - 6 * 86400e3 },
  { id: 3, username: 'bob', password: 'bob123', is_admin: false, disabled: false, created_at: NOW - 60 * 86400e3, updated_at: NOW - 10 * 86400e3 },
]

// ---------------------------------------------------------------------------
// 用户管理 / PAT（spec #111，票 B2b-T3/T4 契约同形）：管理页两卡在 mock 上
// 走通。PAT 行永不含令牌值——值只在创建响应出现一次（db 只记名/时间行，
// 与后端「库里只存 SHA-256」对齐）；禁用用户级联删其全部 PAT（踢线语义）。
// 用户动作（建号/禁用/启用/重置密码/PAT 创建/吊销）同步落审计（ADR-0015
// 闭环，同机密/审计票 #110 纪律）。
// ---------------------------------------------------------------------------

/** 用户清单（server users.rs list 同形：含已禁用、按用户名排序、无密码）。 */
export function listUsers(): UserResponse[] {
  return [...USERS]
    .sort((a, b) => a.username.localeCompare(b.username))
    .map(({ password: _password, ...row }) => row)
}

/** 全局 admin 判定（server policy.rs RequireGlobalAdmin 同形）。 */
export function isGlobalAdmin(username: string): boolean {
  return USERS.find((u) => u.username === username)?.is_admin ?? false
}

/** 用户名合法性（server validate_new_account 同形：1-64 位字母数字或 `_ . -`）。 */
export function validUsername(name: string): boolean {
  return name.length >= 1 && name.length <= 64 && /^[A-Za-z0-9_.-]+$/.test(name)
}

/** 建号（409 冲突由 handler 裁决；此处只管落行）。 */
export function createUser(username: string, password: string, isAdmin: boolean): UserResponse {
  const user: FixtureUser = {
    id: Math.max(...USERS.map((u) => u.id)) + 1,
    username,
    password,
    is_admin: isAdmin,
    disabled: false,
    created_at: Date.now(),
    updated_at: Date.now(),
  }
  USERS.push(user)
  const { password: _password, ...row } = user
  return row
}

/** 禁用/启用（server PATCH 语义：禁用即踢线——session 与 PAT 同删）。返回
 *  null = 用户不存在，`last_enabled_admin` = 不能禁用最后一位仍启用的
 *  全局管理员。 */
export function patchUser(
  name: string,
  disabled: boolean,
): UserResponse | 'last_enabled_admin' | null {
  const user = USERS.find((u) => u.username === name)
  if (user == null) return null
  if (
    disabled &&
    user.is_admin &&
    !user.disabled &&
    USERS.filter((candidate) => candidate.is_admin && !candidate.disabled).length === 1
  ) {
    return 'last_enabled_admin'
  }
  user.disabled = disabled
  user.updated_at = Date.now()
  if (disabled) PATS.set(name, []) // 踢线：PAT 同秒全删（server 同事务级联）
  const { password: _password, ...row } = user
  return row
}

/** 代办重置密码（成功 204 由 handler 裁决）。返回 false = 用户不存在。 */
export function resetUserPassword(name: string, newPassword: string): boolean {
  const user = USERS.find((u) => u.username === name)
  if (user == null) return false
  user.password = newPassword
  user.updated_at = Date.now()
  return true
}

/** PAT 行（无值形态：名/时间/过期——令牌值任何端点不回显）。 */
export interface FixturePat {
  id: number
  name: string
  expires_at: number | null
  created_at: number
}

const PATS = new Map<string, FixturePat[]>([
  [
    'admin',
    [
      { id: 1, name: 'ci-deploy', expires_at: null, created_at: NOW - 20 * 86400e3 },
      { id: 2, name: 'nightly-cleanup', expires_at: NOW + 30 * 86400e3, created_at: NOW - 5 * 86400e3 },
    ],
  ],
  ['alice', [{ id: 3, name: 'laptop-cli', expires_at: null, created_at: NOW - 10 * 86400e3 }]],
])

let nextPatId = 4

/** 某用户的 PAT 清单（owner 本人语义由 handler 守卫；值形态不存在）。 */
export function patsOf(user: string): FixturePat[] {
  return PATS.get(user) ?? []
}

/** 建 PAT 行（handler 生成一次性令牌返回；db 只记行）。 */
export function addPat(user: string, name: string, expiresAt: number | null): FixturePat {
  const row: FixturePat = { id: nextPatId++, name, expires_at: expiresAt, created_at: Date.now() }
  const list = PATS.get(user) ?? []
  list.push(row)
  PATS.set(user, list)
  return row
}

/** 吊销 PAT（id + 属主双条件——他人的 id 不命中即 404 同形，不暴露存在性）。 */
export function revokePat(user: string, id: number): FixturePat | null {
  const list = PATS.get(user) ?? []
  const row = list.find((p) => p.id === id)
  if (row == null) return null
  PATS.set(
    user,
    list.filter((p) => p.id !== id),
  )
  return row
}

// ---------------------------------------------------------------------------
// 项目
// ---------------------------------------------------------------------------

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

export const PROJECTS: ProjectResponse[] = [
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
  const user = USERS.find((u) => u.username === username)
  if (user?.is_admin) return 'admin'
  return PROJECT_MEMBERS.get(project)?.find((m) => m.username === username)?.role ?? null
}

/** 用户目录可读判定（server users.rs directory：全局 admin 或任一项目 admin）。 */
export function isAnyProjectAdmin(username: string): boolean {
  const user = USERS.find((u) => u.username === username)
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
    if (!USERS.some((u) => u.username === a.username)) return a.username
  }
  return null
}

/** 整组替换项目成员（username → user_id 由 USERS 解析）。 */
export function replaceMembersOf(project: string, assignments: MemberAssignment[]): MemberResponse[] {
  const rows: MemberResponse[] = assignments.map((a) => ({
    user_id: USERS.find((u) => u.username === a.username)?.id ?? 0,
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
// 流水线定义（model Pipeline JSON 形态的 fixture：参数 + 阶段/任务声明）
// ---------------------------------------------------------------------------

export interface FixtureStepDecl {
  /** 步骤名（SSE step_start 事件回显用；空串 = 未命名 shell 步骤）。 */
  name: string
  /** 命令行（Agent 始终回显进日志，ADR-0013）。 */
  command: string
}

export interface FixtureJobDecl {
  name: string
  labels?: string[]
  allow_failure?: boolean
  artifact_uploads?: { name: string; path: string }[]
  steps: FixtureStepDecl[]
}

export interface FixtureStageDecl {
  name: string
  jobs: FixtureJobDecl[]
}

export interface FixturePipeline {
  project: string
  name: string
  parameters: ModelParameterDecl[]
  stages: FixtureStageDecl[]
}

function stepsOf(job: string): FixtureStepDecl[] {
  return [
    { name: 'checkout', command: 'git clone --depth 1 $SISYPHUS_REPO . && git checkout $SISYPHUS_COMMIT' },
    { name: job, command: `make ${job}` },
    { name: 'cleanup', command: 'rm -rf .cache' },
  ]
}

/** 标准 main 流水线：build（compile/unit-test）→ check（lint + audit 豁免）。 */
function mainPipeline(project: string, parameters: ModelParameterDecl[] = []): FixturePipeline {
  return {
    project,
    name: 'main',
    parameters,
    stages: [
      {
        name: 'build',
        jobs: [
          { name: 'compile', labels: ['linux'], steps: stepsOf('compile') },
          { name: 'unit-test', labels: ['linux'], steps: stepsOf('unit-test') },
        ],
      },
      {
        name: 'check',
        jobs: [
          { name: 'lint', labels: ['linux'], steps: stepsOf('lint') },
          { name: 'audit', labels: ['linux'], allow_failure: true, steps: stepsOf('audit') },
        ],
      },
    ],
  }
}

/** 标准 release 流水线：参数化 + 产物上传（详情页产物区/触发对话框消费）。 */
function releasePipeline(project: string): FixturePipeline {
  return {
    project,
    name: 'release',
    parameters: [
      { name: 'version', type: 'string', required: true },
      { name: 'channel', type: 'enum', choices: ['stable', 'beta'], default: 'stable' },
      { name: 'dry_run', type: 'bool', default: false },
    ],
    stages: [
      { name: 'build', jobs: [{ name: 'compile', labels: ['linux'], steps: stepsOf('compile') }] },
      {
        name: 'package',
        jobs: [
          {
            name: 'package',
            labels: ['linux'],
            artifact_uploads: [
              { name: 'app-linux-amd64.tar.gz', path: 'dist/app-linux-amd64.tar.gz' },
              { name: 'checksums.txt', path: 'dist/checksums.txt' },
            ],
            steps: stepsOf('package'),
          },
        ],
      },
      {
        name: 'verify',
        jobs: [
          { name: 'smoke', labels: ['linux'], steps: stepsOf('smoke') },
          { name: 'sign', labels: ['linux'], steps: stepsOf('sign') },
        ],
      },
    ],
  }
}

function extraPipeline(project: string, name: string, jobs: string[]): FixturePipeline {
  return {
    project,
    name,
    parameters: [],
    stages: [{ name: 'main', jobs: jobs.map((j) => ({ name: j, labels: ['linux'], steps: stepsOf(j) })) }],
  }
}

export const PIPELINES: FixturePipeline[] = [
  mainPipeline('web-app', [{ name: 'deploy_target', type: 'enum', choices: ['staging', 'prod'], default: 'staging' }]),
  releasePipeline('web-app'),
  extraPipeline('web-app', 'nightly', ['e2e-chrome', 'e2e-firefox']),
  mainPipeline('api-gateway'),
  releasePipeline('api-gateway'),
  extraPipeline('api-gateway', 'integration', ['contract-test', 'load-test']),
  mainPipeline('cli-tool'),
  releasePipeline('cli-tool'),
  extraPipeline('cli-tool', 'docs', ['build-docs']),
  mainPipeline('mobile-app'),
  releasePipeline('mobile-app'),
  mainPipeline('infra-terraform'),
  releasePipeline('infra-terraform'),
  mainPipeline('sdk-python'),
  releasePipeline('sdk-python'),
  mainPipeline('data-pipeline'),
  releasePipeline('data-pipeline'),
  mainPipeline('docs-site'),
  releasePipeline('docs-site'),
  mainPipeline('android-sdk'),
  releasePipeline('android-sdk'),
  mainPipeline('empty-repo'),
  releasePipeline('empty-repo'),
]

/** android-sdk/main 首任务要求 gpu 标签——无 Agent 满足，且其最新一条构建
 *  强制为排队（排队原因 missing_labels 的演示源，概览 has_no_match 警示态）。 */
const GPU_JOB_PROJECT = 'android-sdk'

export function findPipeline(project: string, pipeline: string): FixturePipeline | null {
  return PIPELINES.find((p) => p.project === project && p.name === pipeline) ?? null
}

// ---------------------------------------------------------------------------
// Pipeline 定义读/存（编辑器闭环，票 #109）：GET 输出 model JSON 形态（fixture
// decl 派生——steps 归 shell tagged union、pipeline 级 env 永发 []），PUT 落
// 运行时 overlay（只进内存，重启回 fixture——mock 数据面不做持久存储）。
// ---------------------------------------------------------------------------

/** 定义存储形态：model JSON + 修订版本语义（server PipelineDefinitionResponse 字段）。 */
export interface StoredPipelineDefinition {
  definition: ModelPipelineDef
  revision: number
  operator: string
  updated_at: number
}

/** fixture decl → model JSON 定义（编辑器消费的完整形态）。fixture step decl 的
 *  `name`（SSE 回显用）不属 model Step，定义输出丢弃。 */
function toModelDefinition(p: FixturePipeline): ModelPipelineDef {
  return {
    name: p.name,
    parameters: p.parameters.map((param) => ({ required: false, ...param })),
    env: [],
    stages: p.stages.map((s) => ({
      name: s.name,
      jobs: s.jobs.map(
        (j): ModelJob => ({
          name: j.name,
          labels: j.labels,
          allow_failure: j.allow_failure,
          artifact_uploads: j.artifact_uploads,
          steps: j.steps.map((st) => ({
            type: 'shell',
            config: { command: st.command, shell: null },
          })),
        }),
      ),
    })),
  }
}

/** 已保存定义的运行时 overlay（key = `${project}/${pipeline}`）。 */
const savedDefinitions = new Map<string, StoredPipelineDefinition>()

/** fixture 流水线的演示基线修订版本（「已保存过几轮」态；overlay 首存沿用同基线）。 */
const FIXTURE_BASE_REVISION = 3

/** 读定义：overlay 优先，fixture 派生兜底；不存在 → null（handlers 映射 404）。 */
export function getPipelineDefinition(
  project: string,
  pipeline: string,
): StoredPipelineDefinition | null {
  const key = `${project}/${pipeline}`
  const saved = savedDefinitions.get(key)
  if (saved != null) return saved
  const fixture = findPipeline(project, pipeline)
  if (fixture == null) return null
  return {
    definition: toModelDefinition(fixture),
    revision: FIXTURE_BASE_REVISION,
    operator: 'admin',
    updated_at: NOW - 86400e3,
  }
}

/** 存定义（upsert，server Revision 语义同形）：新 pipeline 首存 revision=1，
 *  已有定义（overlay 或 fixture）续存 +1。返回落库后的存储形态。 */
export function savePipelineDefinition(
  project: string,
  pipeline: string,
  definition: ModelPipelineDef,
  operator: string,
): StoredPipelineDefinition {
  const key = `${project}/${pipeline}`
  const prev = savedDefinitions.get(key)
  const base =
    prev?.revision ?? (findPipeline(project, pipeline) != null ? FIXTURE_BASE_REVISION : 0)
  // updated_at 是 overlay 时刻（非确定性）——与 fixture 的确定性 NOW 基线不同，
  // 契约测试不断言其具体值。
  const stored: StoredPipelineDefinition = {
    definition,
    revision: base + 1,
    operator,
    updated_at: Date.now(),
  }
  savedDefinitions.set(key, stored)
  return stored
}

/** 流水线清单（契约票 #105，P1）：按调用者项目可见性过滤，(project,
 * pipeline) 字典序（sort 稳定，定义顺序即同名兜底序）；updated_at 按序确定性
 * 回溯（清单条目只需稳定，不承载真实编辑时刻）。 */
export function pipelineListItemsFor(username: string): PipelineListResponse {
  const items = PIPELINES
    .filter((pipeline) => projectRoleOf(username, pipeline.project) != null)
    .sort((a, b) => a.project.localeCompare(b.project) || a.name.localeCompare(b.name))
    .map((p, i) => ({ project: p.project, pipeline: p.name, updated_at: NOW - (i + 1) * 3600e3 }))
  return { items, total: items.length }
}

/** 管理员默认清单（兼容 fixture 调用方）。 */
export function pipelineListItems(): PipelineListResponse {
  return pipelineListItemsFor('admin')
}

/** 项目卡片使用的流水线定义数量（与权威清单同一 fixture 来源）。 */
export function pipelineCountOf(project: string): number {
  return PIPELINES.filter((pipeline) => pipeline.project === project).length
}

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
let nextBuildId = 1

// 模块加载时全量生成（确定性；多测试/多请求共享同一份）。
// 空态演示：这些 (project, pipeline) 对保持零构建（构建列表空态）。
const EMPTY_PIPELINES = new Set(['empty-repo/main', 'empty-repo/release', 'docs-site/release'])

{
  let seed = 20260829
  for (const [pipelineIndex, pl] of PIPELINES.entries()) {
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
      nextBuildId = Math.max(nextBuildId, number)
    }
    BUILD_RECORDS.set(key, records)
  }
  nextBuildId += 1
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
// Agent fixture（多状态：在线/离线/停用/排空升级中/版本不兼容）
//
// cpu_usage / memory_usage（契约票 #102）：随心跳上报的利用率百分比。
// 上报能力自 Agent v1.4 起——更旧版本（build-05 v1.3.0、build-07 v0.9.5）
// 固定 null（页面「—」路径）；离线 Agent 保留最后心跳值（与 disk_usage
// 现状一致）。新建 Agent 条目（未上线无心跳）同样为 null。
// ---------------------------------------------------------------------------

const AGENT_VERSION_TARGET: VersionDto = { major: 1, minor: 5, patch: 0 }

function version(major: number, minor: number, patch: number): VersionDto {
  return { major, minor, patch }
}

function disk(usedGb: number, cacheMb: number, workspaceMb: number) {
  return {
    volumes: [{ mount_point: '/', total_bytes: 500e9, free_bytes: (500 - usedGb) * 1e9 }],
    cache_bytes: cacheMb * 1e6,
    workspace_bytes: workspaceMb * 1e6,
  }
}

export const AGENTS: AgentResponse[] = [
  {
    name: 'build-01',
    online: true,
    disabled: false,
    system_labels: ['linux', 'docker'],
    custom_labels: ['rust'],
    max_concurrency: 4,
    active_jobs: 1,
    last_seen_at: NOW - 15e3,
    disk_usage: disk(120, 2400, 1800),
    agent_version: AGENT_VERSION_TARGET,
    version_compatible: true,
    draining: false,
    upgrade_phase: null,
    upgrade_error: null,
    cpu_usage: 48,
    memory_usage: 41,
    created_at: NOW - 60 * 86400e3,
    updated_at: NOW - 15e3,
  },
  {
    name: 'build-02',
    online: true,
    disabled: false,
    system_labels: ['linux'],
    custom_labels: [],
    max_concurrency: 2,
    active_jobs: 0,
    last_seen_at: NOW - 22e3,
    disk_usage: disk(80, 900, 300),
    agent_version: version(1, 4, 2),
    version_compatible: true,
    draining: false,
    upgrade_phase: null,
    upgrade_error: null,
    cpu_usage: 3,
    memory_usage: 12,
    created_at: NOW - 55 * 86400e3,
    updated_at: NOW - 22e3,
  },
  {
    name: 'build-03',
    online: true,
    disabled: false,
    system_labels: ['windows', 'docker'],
    custom_labels: [],
    max_concurrency: 4,
    active_jobs: 4,
    last_seen_at: NOW - 9e3,
    disk_usage: disk(300, 5200, 4100),
    agent_version: AGENT_VERSION_TARGET,
    version_compatible: true,
    draining: false,
    upgrade_phase: null,
    upgrade_error: null,
    cpu_usage: 93,
    memory_usage: 78,
    created_at: NOW - 40 * 86400e3,
    updated_at: NOW - 9e3,
  },
  {
    name: 'build-04',
    log_buffer: {
      bytes: 19e9,
      capacity_bytes: 20e9,
      pending_archives: 1,
      pressured: true,
      last_error: 'archive retry deferred',
      reported_at: NOW - 2 * 3600e3,
    },
    online: false,
    disabled: false,
    system_labels: ['linux', 'docker'],
    custom_labels: [],
    max_concurrency: 4,
    active_jobs: 0,
    last_seen_at: NOW - 2 * 3600e3,
    disk_usage: disk(95, 1100, 640),
    agent_version: version(1, 4, 0),
    version_compatible: true,
    draining: false,
    upgrade_phase: null,
    upgrade_error: null,
    cpu_usage: 12,
    memory_usage: 30,
    created_at: NOW - 50 * 86400e3,
    updated_at: NOW - 2 * 3600e3,
  },
  {
    name: 'build-05',
    online: false,
    disabled: true,
    system_labels: ['macos'],
    custom_labels: [],
    max_concurrency: 2,
    active_jobs: 0,
    last_seen_at: NOW - 12 * 86400e3,
    disk_usage: disk(60, 100, 90),
    agent_version: version(1, 3, 0),
    version_compatible: true,
    draining: false,
    upgrade_phase: null,
    upgrade_error: null,
    cpu_usage: null,
    memory_usage: null,
    created_at: NOW - 70 * 86400e3,
    updated_at: NOW - 12 * 86400e3,
  },
  {
    name: 'build-06',
    online: true,
    disabled: false,
    system_labels: ['linux'],
    custom_labels: [],
    max_concurrency: 2,
    active_jobs: 1,
    last_seen_at: NOW - 11e3,
    disk_usage: disk(140, 700, 520),
    agent_version: version(1, 4, 1),
    version_compatible: true,
    draining: true,
    upgrade_phase: 'downloading',
    upgrade_error: null,
    cpu_usage: 8,
    memory_usage: 22,
    created_at: NOW - 30 * 86400e3,
    updated_at: NOW - 5 * 60e3,
  },
  {
    name: 'build-07',
    online: true,
    disabled: false,
    system_labels: ['linux'],
    custom_labels: [],
    max_concurrency: 4,
    active_jobs: 0,
    last_seen_at: NOW - 30e3,
    disk_usage: disk(210, 3300, 2900),
    agent_version: version(0, 9, 5),
    version_compatible: false,
    draining: false,
    upgrade_phase: null,
    upgrade_error: null,
    cpu_usage: null,
    memory_usage: null,
    created_at: NOW - 80 * 86400e3,
    updated_at: NOW - 30e3,
  },
]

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

// ---------------------------------------------------------------------------
// 升级包（spec #111，票 #76/B5-T4 契约同形，ADR-0017）：升级页上传/全量/
// 单台在 mock 上走通。包名按 ADR-0010 规范解析（版本 + 目标三元组）；窗口
// 校验（≥ N-1 且 ≤ Server）窗外拒收；全量升级 = 向所有「版本非目标包」的
// 未停用 Agent 下发（target Agent 自排空进入 draining 阶段——ADR-0017 语义
// 演示）。上传/删除/升级指令同步落审计。
// ---------------------------------------------------------------------------

/** Server 版本（窗口上界；fixture Agent 目标版本同源）。 */
export const SERVER_VERSION: VersionDto = AGENT_VERSION_TARGET

/** 版本比较（a < b）。 */
function versionLt(a: VersionDto, b: VersionDto): boolean {
  return a.major !== b.major
    ? a.major < b.major
    : a.minor !== b.minor
      ? a.minor < b.minor
      : a.patch < b.patch
}

/** 版本相等（null 版本永不等于任何版本——从未握手的机器总要升级）。 */
function versionEq(a: VersionDto | null | undefined, b: VersionDto): boolean {
  return (
    a != null && a.major === b.major && a.minor === b.minor && a.patch === b.patch
  )
}

/** N-1 窗口下界（minor 减一；major 差即窗外——v1 语义够用）。 */
function windowFloor(): VersionDto {
  const { major, minor, patch } = SERVER_VERSION
  return minor > 0 ? { major, minor: minor - 1, patch } : { major: major - 1, minor: 0, patch }
}

/** 包名 → 确定性 sha256（十六进制 64 位；演示校验和形态，非真哈希）。 */
function pkgSha(packageName: string): string {
  const rng = mulberry32([...packageName].reduce((s, c) => s + c.charCodeAt(0), 0))
  return Array.from({ length: 64 }, () => '0123456789abcdef'[Math.floor(rng() * 16)]).join('')
}

function pkg(
  name: string,
  version: VersionDto,
  targetOs: string,
  targetArch: string,
  sizeMb: number,
  agoDays: number,
): UpgradePackageResponse {
  return {
    package_name: name,
    version,
    target_os: targetOs,
    target_arch: targetArch,
    size: Math.round(sizeMb * 1e6),
    sha256: pkgSha(name),
    created_at: NOW - agoDays * 86400e3,
  }
}

export const UPGRADE_PACKAGES: UpgradePackageResponse[] = [
  pkg('sisyphus-agent-1.5.0-linux-x86_64.tar.gz', version(1, 5, 0), 'linux', 'x86_64', 18.4, 6),
  pkg('sisyphus-agent-1.5.0-linux-aarch64.tar.gz', version(1, 5, 0), 'linux', 'aarch64', 17.1, 6),
  pkg('sisyphus-agent-1.5.0-windows-x86_64.zip', version(1, 5, 0), 'windows', 'x86_64', 19.8, 5),
  pkg('sisyphus-agent-1.4.3-macos-x86_64.tar.gz', version(1, 4, 3), 'macos', 'x86_64', 16.2, 20),
]

/** ADR-0010 包名规范：sisyphus-agent-<ver>-<os>-<arch>.<suffix>。 */
const PKG_NAME_RE =
  /^sisyphus-agent-(\d+)\.(\d+)\.(\d+)-(linux|macos|windows)-(x86_64|aarch64)\.(?:tar\.gz|zip|tar)$/

/** 上传结果：ok（已落包，含解析出的元数据）| name_invalid（422）| window（409）。 */
export type UploadPackageResult =
  | { ok: UpgradePackageResponse }
  | { error: 'name_invalid' | 'window' }

/** 上传升级包：文件名解析（版本 + 目标三元组）+ 窗口校验（≥ N-1 且 ≤
 *  Server）+ 落包（同名重传覆盖）。size = 上传字节数。 */
export function uploadUpgradePackage(packageName: string, size: number): UploadPackageResult {
  const m = PKG_NAME_RE.exec(packageName)
  if (m == null) return { error: 'name_invalid' }
  const version = { major: Number(m[1]), minor: Number(m[2]), patch: Number(m[3]) }
  const floor = windowFloor()
  if (versionLt(version, floor) || versionLt(SERVER_VERSION, version)) {
    return { error: 'window' }
  }
  const row: UpgradePackageResponse = {
    package_name: packageName,
    version,
    target_os: m[4] as string,
    target_arch: m[5] as string,
    size,
    sha256: pkgSha(packageName),
    created_at: Date.now(),
  }
  const i = UPGRADE_PACKAGES.findIndex((p) => p.package_name === packageName)
  if (i >= 0) UPGRADE_PACKAGES[i] = row
  else UPGRADE_PACKAGES.push(row)
  return { ok: row }
}

/** 删除升级包。返回 false = 不存在（handler 404）。 */
export function deleteUpgradePackage(packageName: string): boolean {
  const i = UPGRADE_PACKAGES.findIndex((p) => p.package_name === packageName)
  if (i < 0) return false
  UPGRADE_PACKAGES.splice(i, 1)
  return true
}

/** Agent 收到升级指令的 mock 落定（ADR-0017：Agent 侧自排空 → 下载 → …）：
 *  排空置位 + 阶段登记 draining（后续阶段演示由人工重载体验，mock 不模拟
 *  异步推进）。 */
function applyUpgrade(agent: AgentResponse): void {
  agent.draining = true
  agent.upgrade_phase = 'draining'
  agent.upgrade_error = null
  agent.updated_at = Date.now()
}

/** 全量升级（server upgrade_all 同形）：跳过停用与已在目标版本者，其余
 *  下发（issued）并落 draining。返回 summary + 下发目标名（审计 detail 用）。 */
export function upgradeAllAgents(
  pkgRow: UpgradePackageResponse,
): { issued: number; skipped: number; targets: string[] } {
  let skipped = 0
  const targets: string[] = []
  for (const agent of AGENTS) {
    if (agent.disabled) continue
    if (versionEq(agent.agent_version, pkgRow.version)) {
      skipped += 1
      continue
    }
    applyUpgrade(agent)
    targets.push(agent.name)
  }
  return { issued: targets.length, skipped, targets }
}

/** 单台升级（server upgrade_one 同形）：返回落定后的 Agent | 'already'
 *  （已在目标版本，409）| null（Agent 不存在）。 */
export function upgradeOneAgent(
  name: string,
  pkgRow: UpgradePackageResponse,
): AgentResponse | 'already' | null {
  const agent = AGENTS.find((a) => a.name === name)
  if (agent == null) return null
  if (versionEq(agent.agent_version, pkgRow.version)) return 'already'
  applyUpgrade(agent)
  return agent
}


// 按机器名确定性生成（在线机器经通道往返可达；离线机器 handler 层 409，
// 不会走到这里）。
// ---------------------------------------------------------------------------

/** 某构建机的工作区条目（确定性可复现；按名散列出 0–3 条）。 */
export function workspaceEntriesOf(agentName: string): WorkspaceEntry[] {
  const rng = mulberry32([...agentName].reduce((s, c) => s + c.charCodeAt(0), 0))
  const jobs: [string, string][] = [
    ['web-app', 'main'],
    ['api-gateway', 'release'],
    ['core', 'main'],
  ]
  const count = Math.floor(rng() * 4)
  const fallback: [string, string] = ['web-app', 'main']
  return Array.from({ length: count }, (_, i) => {
    const [pipeline, job] = jobs[Math.floor(rng() * jobs.length)] ?? fallback
    return {
      pipeline,
      job: `${job}-${Math.floor(rng() * 20) + 1}`,
      path: `/var/lib/sisyphus/workspaces/${agentName}/${pipeline}/${job}-${i + 1}`,
      last_used_at_ms: NOW - Math.floor(rng() * 3 * 86400e3),
    }
  })
}

/** 某构建机的缓存条目（同上确定性散列）。 */
export function cacheEntriesOf(agentName: string): CacheEntry[] {
  const rng = mulberry32([...agentName].reduce((s, c) => s + c.charCodeAt(0) * 7, 0))
  const pipelines = ['web-app/main', 'api-gateway/release'] as const
  const count = Math.floor(rng() * 3)
  return Array.from({ length: count }, (_, i) => {
    const pipeline: string = pipelines[Math.floor(rng() * pipelines.length)] ?? pipelines[0]
    return {
      key: `cargo-registry-${pipeline}-${i + 1}-a1b2c3d4`,
      pipeline,
      size_bytes: Math.floor(rng() * 1800 + 120) * 1e6,
      last_used_at_ms: NOW - Math.floor(rng() * 7 * 86400e3),
    }
  })
}

// ---------------------------------------------------------------------------
// 收藏流水线（契约票 #104，W8 裁定）：用户级收藏（按会话用户归属）。
// admin 预置两条收藏（工作台面板有内容可演示；逐条取消收藏可走空态），
// 其他用户空收藏（空态引导去流水线页）。
// ---------------------------------------------------------------------------

interface FixtureFavorite {
  project: string
  pipeline: string
  added_at: number
}

const FAVORITES = new Map<string, FixtureFavorite[]>([
  [
    'admin',
    [
      { project: 'web-app', pipeline: 'main', added_at: NOW - 3 * 86400e3 },
      { project: 'api-gateway', pipeline: 'release', added_at: NOW - 86400e3 },
    ],
  ],
])

/** 某用户的收藏清单（按收藏时刻倒序）。 */
export function favoritesOf(user: string): FixtureFavorite[] {
  return [...(FAVORITES.get(user) ?? [])].sort((a, b) => b.added_at - a.added_at)
}

/** 收藏流水线（幂等）。返回 false = 流水线不存在（handler 404）。 */
export function addFavorite(user: string, project: string, pipeline: string): boolean {
  if (findPipeline(project, pipeline) == null) return false
  const list = FAVORITES.get(user) ?? []
  if (!list.some((f) => f.project === project && f.pipeline === pipeline)) {
    list.push({ project, pipeline, added_at: Date.now() })
  }
  FAVORITES.set(user, list)
  return true
}

/** 取消收藏（幂等：未收藏删除无事发生）。 */
export function removeFavorite(user: string, project: string, pipeline: string): void {
  const list = FAVORITES.get(user)
  if (list == null) return
  FAVORITES.set(
    user,
    list.filter((f) => !(f.project === project && f.pipeline === pipeline)),
  )
}

/** 收藏条目 → 响应（latest_build 由调用侧传入合并后的最近构建概要）。
 *  从未运行 → null（页面显示「未运行」，不造假）。 */
export function favoriteResponse(
  f: FixtureFavorite,
  latest: FavoriteLatestBuildDto | null,
): PipelineFavoriteResponse {
  return { project: f.project, pipeline: f.pipeline, added_at: f.added_at, latest_build: latest }
}

/** 构建概要集 → 最近构建摘要（号最大者；无构建 null）。 */
export function latestBuildOf(summaries: BuildSummaryResponse[]): FavoriteLatestBuildDto | null {
  let latest: BuildSummaryResponse | null = null
  for (const s of summaries) {
    if (latest == null || s.number > latest.number) latest = s
  }
  if (latest == null) return null
  return {
    number: latest.number,
    status: latest.status,
    started_at: latest.started_at,
    finished_at: latest.finished_at,
  }
}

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
  const online = AGENTS.filter((a) => a.online && !a.disabled)
  const slotsTotal = online.reduce((sum, a) => sum + a.max_concurrency, 0)
  const slotsUsed = online.reduce((sum, a) => sum + a.active_jobs, 0)

  // fixture + 动态合并（同号动态优先；被删 fixture 构建摘除）。
  const byRef = new Map<string, { project: string; pipeline: string; summary: BuildSummaryResponse }>()
  for (const r of ALL_RECORDS) {
    if (DELETED_BUILDS.has(buildRef(r.key, r.summary.number))) continue
    byRef.set(`${r.key}#${r.summary.number}`, {
      project: r.key.split('/')[0] as string,
      pipeline: r.key.split('/')[1] as string,
      summary: r.summary,
    })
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

/** 触发新的 fixture 外动态构建时的起始号（per-pipeline 递增，engine.ts 消费）。 */
export function nextBuildNumber(project: string, pipeline: string): number {
  const maxFixture = Math.max(0, ...buildSummaries(project, pipeline).map((s) => s.number))
  return maxFixture + 1
}

// ---------------------------------------------------------------------------
// 流水线统计（契约票 #102 口径冻结）：按给定构建概要集聚合成功率/平均耗时
// + 最近一条构建。聚合逻辑单点在 db.ts，handlers 层传入「fixture + 动态」
// 合并后的概要（与构建列表同一合并规则，同号动态优先）。
// ---------------------------------------------------------------------------

/** 统计窗口合法域：1..=100。缺省/非数值 → 缺省 20；数值越界 → 取边界值
 *  （1 或 100）；再与 total_builds 取小（窗口不超过实际构建数）。钳制
 *  单点在本函数——handler 只透传原始参数，不预钳制。 */
export const STATS_WINDOW_MAX = 100
export const STATS_WINDOW_DEFAULT = 20

/** 构建终态四类（succeeded/failed/cancelled/timeout；成功率分母口径）。
 *  单点常量——统计聚合与展示派生共用，新增终态只改这一处。 */
export const TERMINAL_STATUSES = ['succeeded', 'failed', 'cancelled', 'timeout'] as const

function isTerminalStatus(status: BuildStatusDto): boolean {
  return (TERMINAL_STATUSES as readonly string[]).includes(status)
}

/** 概要集 → 统计响应（口径见 PipelineStatsResponse 注释）。 */
export function pipelineStatsFrom(
  summaries: BuildSummaryResponse[],
  totalBuilds: number,
  requestedWindow: number,
): PipelineStatsResponse {
  const bounded = Number.isFinite(requestedWindow) ? Math.floor(requestedWindow) : STATS_WINDOW_DEFAULT
  const window = Math.min(Math.max(1, bounded), totalBuilds, STATS_WINDOW_MAX)
  const recent = [...summaries].sort((a, b) => b.number - a.number)
  const inWindow = recent.slice(0, window)
  const terminal = inWindow.filter((s) => isTerminalStatus(s.status))
  const succeeded = terminal.filter((s) => s.status === 'succeeded')
  const durations = terminal
    .filter((s) => s.started_at != null && s.finished_at != null)
    .map((s) => (s.finished_at as number) - (s.started_at as number))
  const latest = recent[0] ?? null
  return {
    window,
    total_builds: totalBuilds,
    terminal_count: terminal.length,
    succeeded_count: succeeded.length,
    success_rate: terminal.length > 0 ? Math.round((succeeded.length / terminal.length) * 1000) / 10 : null,
    avg_duration_ms:
      durations.length > 0
        ? Math.round(durations.reduce((sum, d) => sum + d, 0) / durations.length)
        : null,
    latest_build: latest == null ? null : {
      number: latest.number,
      status: latest.status,
      trigger: latest.trigger,
      started_at: latest.started_at,
      finished_at: latest.finished_at,
    },
  }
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

// ---------------------------------------------------------------------------
// 审计日志（spec #110，ADR-0015）：全局 admin 安全事件回放 fixture。
// 覆盖多用户/多项目/多事件类型（含机密只记名 detail、非项目域 project=null），
// 时间倒序（新事件在前——查询契约由后端保证，fixture 生成即倒序）。
// handlers 层的机密写/删同步 insertAudit（页面动作 → 审计可回放闭环）。
// ---------------------------------------------------------------------------

export interface FixtureAuditEntry {
  id: number
  ts: number
  actor: string
  event: AuditEventDto
  project: string | null
  detail: Record<string, unknown> | null
}

/** 全量审计条目（生成即按 ts 倒序；id 递增——新事件 id 更大）。 */
const AUDIT: FixtureAuditEntry[] = (() => {
  interface Seed {
    actor: string
    event: AuditEventDto
    project: string | null
    detail: Record<string, unknown> | null
    agoMs: number
  }
  const seeds: Seed[] = [
    { actor: 'admin', event: 'secret_created', project: 'web-app', detail: { secret: 'NPM_TOKEN' }, agoMs: 2 * 3600e3 },
    { actor: 'alice', event: 'login_success', project: null, detail: null, agoMs: 5 * 3600e3 },
    { actor: 'admin', event: 'scm_credential_set', project: 'api-gateway', detail: null, agoMs: 9 * 3600e3 },
    { actor: 'admin', event: 'secret_overwritten', project: 'web-app', detail: { secret: 'DEPLOY_KEY' }, agoMs: 26 * 3600e3 },
    { actor: 'bob', event: 'login_failure', project: null, detail: null, agoMs: 30 * 3600e3 },
    { actor: 'admin', event: 'user_created', project: null, detail: { username: 'bob' }, agoMs: 2 * 86400e3 },
    { actor: 'alice', event: 'member_roles_changed', project: 'web-app', detail: { members: [{ username: 'bob', role: 'viewer' }] }, agoMs: 3 * 86400e3 },
    { actor: 'admin', event: 'pat_created', project: null, detail: { name: 'ci-token' }, agoMs: 4 * 86400e3 },
    { actor: 'admin', event: 'secret_created', project: 'api-gateway', detail: { secret: 'DOCKERHUB_TOKEN' }, agoMs: 5 * 86400e3 },
    { actor: 'alice', event: 'project_created', project: 'web-app', detail: null, agoMs: 6 * 86400e3 },
    { actor: 'admin', event: 'agent_registered', project: null, detail: { agent: 'build-01' }, agoMs: 7 * 86400e3 },
    { actor: 'admin', event: 'agent_created', project: null, detail: { agent: 'build-02' }, agoMs: 8 * 86400e3 },
    { actor: 'alice', event: 'login_success', project: null, detail: null, agoMs: 9 * 86400e3 },
    { actor: 'bob', event: 'login_success', project: null, detail: null, agoMs: 10 * 86400e3 },
    { actor: 'admin', event: 'password_reset', project: null, detail: { username: 'bob' }, agoMs: 12 * 86400e3 },
    { actor: 'admin', event: 'pat_revoked', project: null, detail: { name: 'old-token' }, agoMs: 15 * 86400e3 },
    { actor: 'admin', event: 'user_disabled', project: null, detail: { username: 'carol' }, agoMs: 20 * 86400e3 },
    { actor: 'admin', event: 'agent_disabled', project: null, detail: { agent: 'build-07' }, agoMs: 25 * 86400e3 },
    { actor: 'alice', event: 'logout', project: null, detail: null, agoMs: 30 * 86400e3 },
    { actor: 'admin', event: 'secret_deleted', project: 'web-app', detail: { secret: 'OLD_TOKEN' }, agoMs: 40 * 86400e3 },
    { actor: 'admin', event: 'user_enabled', project: null, detail: { username: 'bob' }, agoMs: 50 * 86400e3 },
    { actor: 'admin', event: 'secret_created', project: 'web-app', detail: { secret: 'SSH_HOST_KEY' }, agoMs: 60 * 86400e3 },
  ]
  // ts = NOW - agoMs（晚事件 agoMs 更小 → 排前，时间倒序成立）。
  const rows = seeds.map((s, i) => ({
    id: seeds.length - i,
    ts: NOW - s.agoMs,
    actor: s.actor,
    event: s.event,
    project: s.project,
    detail: s.detail,
  }))
  // 双保险排序：不依赖 seeds 书写顺序（ts 倒序 → id 倒序）。
  return rows.sort((a, b) => b.ts - a.ts)
})()

/** 下一行 id（handlers 层动作落审计时取用；递增不回收）。 */
let auditNextId = AUDIT.length + 1

/** 落一条审计事件（handlers 层动作闭环调用：机密写/删等）。 */
export function insertAudit(
  actor: string,
  event: AuditEventDto,
  project: string | null,
  detail: Record<string, unknown> | null,
): void {
  AUDIT.unshift({ id: auditNextId++, ts: Date.now(), actor, event, project, detail })
}

/** 审计查询（过滤全部可选 AND 组合 + limit/offset 分页；时间倒序由
 *  AUDIT 生成序保证）。参数合法性（limit 1..=200 / offset 非负 / event
 *  取值域）由 handler 层 422 裁决（audit.rs parse_filter/parse_paging 同形），
 *  这里只做纯查询。 */
export function queryAudit(filter: {
  since?: number
  until?: number
  user?: string
  project?: string
  event?: AuditEventDto
  limit: number
  offset: number
}): FixtureAuditEntry[] {
  const limit = filter.limit
  const matched = AUDIT.filter(
    (e) =>
      (filter.since == null || e.ts >= filter.since) &&
      (filter.until == null || e.ts <= filter.until) &&
      (filter.user == null || filter.user === '' || e.actor === filter.user) &&
      (filter.project == null || filter.project === '' || e.project === filter.project) &&
      (filter.event == null || e.event === filter.event),
  )
  return matched.slice(filter.offset, filter.offset + limit)
}

const effectiveArtifactTransfer = { ...defaultArtifactTransferLimits }
let savedArtifactTransfer = { ...effectiveArtifactTransfer }

export function getArtifactTransferSettings(): ArtifactTransferSettingsResponse {
  const pending_restart = artifactTransferFields.map(({ field }) => field).filter(field => savedArtifactTransfer[field] !== effectiveArtifactTransfer[field])
  return { saved: { ...savedArtifactTransfer }, effective: { ...effectiveArtifactTransfer }, pending_restart, restart_required: pending_restart.length > 0 }
}

export function saveArtifactTransferSettings(limits: ArtifactTransferLimits, actor: string): ArtifactTransferSettingsResponse {
  if (artifactTransferFields.some(({ field }) => limits[field] !== savedArtifactTransfer[field])) {
    insertAudit(actor, 'instance_settings_changed', null, { group: 'artifact_transfer', before: { ...savedArtifactTransfer }, after: { ...limits } })
    savedArtifactTransfer = { ...limits }
  }
  return getArtifactTransferSettings()
}

let effectiveInstanceSettings: InstanceSettings = { registration_enabled: false, metrics_auth: true, runtime: { ...runtimeDefaults } }
let savedInstanceSettings: InstanceSettings = structuredClone(effectiveInstanceSettings)

/** Compare each typed field against the immutable process snapshot. */
export function getInstanceSettings(): InstanceSettingsResponse {
  const pending_restart: InstanceSettingsResponse['pending_restart'] = (['registration_enabled', 'metrics_auth'] as const)
    .filter(field => savedInstanceSettings[field] !== effectiveInstanceSettings[field])
  for (const field of runtimeFields) {
    if (savedInstanceSettings.runtime[field] !== effectiveInstanceSettings.runtime[field]) pending_restart.push(`runtime.${field}`)
  }
  return { saved: structuredClone(savedInstanceSettings), effective: structuredClone(effectiveInstanceSettings), pending_restart, restart_required: pending_restart.length > 0 }
}

export function saveInstanceSettings(update: InstanceSettingsUpdate, actor: string): InstanceSettingsResponse {
  const settings = { ...savedInstanceSettings, ...update }
  if (JSON.stringify(settings) !== JSON.stringify(savedInstanceSettings)) {
    insertAudit(actor, 'instance_settings_changed', null, { before: structuredClone(savedInstanceSettings), after: structuredClone(settings) })
    savedInstanceSettings = structuredClone(settings)
  }
  return getInstanceSettings()
}

/** Setup values are effective when business services first activate. */
export function activateInitialRuntimePolicy(runtime: RuntimePolicy) {
  savedInstanceSettings.runtime = { ...runtime }
  effectiveInstanceSettings = structuredClone(savedInstanceSettings)
}

let smtpSettings: import('@/api/types').SmtpConfigResponse | undefined
export function getSmtpSettings(): import('@/api/types').SmtpConfigState {
  return smtpSettings ? { configured: true, config: { ...smtpSettings } } : { configured: false }
}
export function saveSmtpSettings(input: import('@/api/types').SmtpConfigRequest, actor: string): import('@/api/types').SmtpConfigState {
  const { password, ...values } = input
  const passwordChanged = password != null
  smtpSettings = { ...values, username: values.username ?? null, password_set: passwordChanged ? password !== '' : (smtpSettings?.password_set ?? false) }
  insertAudit(actor, 'smtp_config_changed', null, { ...values, username: values.username ?? null, password_changed: passwordChanged })
  return getSmtpSettings()
}
