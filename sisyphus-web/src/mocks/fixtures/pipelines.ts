import type { BuildStatusDto, BuildSummaryResponse, FavoriteLatestBuildDto, ModelParameterDecl, PipelineFavoriteResponse, PipelineListResponse, PipelineStatsResponse } from '@/api/types'

import type { Job as ModelJob, Pipeline as ModelPipelineDef } from '@/model/pipeline'

import { projectRoleOf } from './projects'
import { NOW } from './shared'
import { collectionReset } from './reset'

// ---------------------------------------------------------------------------
// 流水线定义（model Pipeline JSON 形态的 fixture：参数 + 阶段/任务声明）
// ---------------------------------------------------------------------------

interface FixtureStepDecl {
  /** 步骤名（SSE step_start 事件回显用；空串 = 未命名 shell 步骤）。 */
  name: string
  /** 命令行（Agent 始终回显进日志，ADR-0013）。 */
  command: string
}

interface FixtureJobDecl {
  name: string
  labels?: string[]
  allow_failure?: boolean
  artifact_uploads?: { name: string; path: string }[]
  steps: FixtureStepDecl[]
}

interface FixtureStageDecl {
  name: string
  jobs: FixtureJobDecl[]
}

interface FixturePipeline {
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

const PIPELINES: FixturePipeline[] = [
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
export const GPU_JOB_PROJECT = 'android-sdk'

export function findPipeline(project: string, pipeline: string): FixturePipeline | null {
  return PIPELINES.find((p) => p.project === project && p.name === pipeline) ?? null
}

// ---------------------------------------------------------------------------
// Pipeline 定义读/存（编辑器闭环，票 #109）：GET 输出 model JSON 形态（fixture
// decl 派生——steps 归 shell tagged union、pipeline 级 env 永发 []），PUT 落
// 运行时 overlay（只进内存，重启回 fixture——mock 数据面不做持久存储）。
// ---------------------------------------------------------------------------

/** 定义存储形态：model JSON + 修订版本语义（server PipelineDefinitionResponse 字段）。 */
interface StoredPipelineDefinition {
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

/** 项目卡片使用的流水线定义数量（与权威清单同一 fixture 来源）。 */
export function pipelineCountOf(project: string): number {
  return PIPELINES.filter((pipeline) => pipeline.project === project).length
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
// 流水线统计（契约票 #102 口径冻结）：按给定构建概要集聚合成功率/平均耗时
// + 最近一条构建。聚合逻辑单点在 domain fixture modules，handlers 层传入「fixture + 动态」
// 合并后的概要（与构建列表同一合并规则，同号动态优先）。
// ---------------------------------------------------------------------------

/** 统计窗口合法域：1..=100。缺省/非数值 → 缺省 20；数值越界 → 取边界值
 *  （1 或 100）；再与 total_builds 取小（窗口不超过实际构建数）。钳制
 *  单点在本函数——handler 只透传原始参数，不预钳制。 */
const STATS_WINDOW_MAX = 100
export const STATS_WINDOW_DEFAULT = 20

/** 构建终态四类（succeeded/failed/cancelled/timeout；成功率分母口径）。
 *  单点常量——统计聚合与展示派生共用，新增终态只改这一处。 */
const TERMINAL_STATUSES = ['succeeded', 'failed', 'cancelled', 'timeout'] as const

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

export function allPipelines(): readonly FixturePipeline[] { return PIPELINES }
export function pipelinesForProject(name: string) { return PIPELINES.filter(pipeline => pipeline.project === name) }

const resetFavorites = collectionReset(FAVORITES)
export function resetPipelineFixtures() {
  savedDefinitions.clear()
  resetFavorites()
}
