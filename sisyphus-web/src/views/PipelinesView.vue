<script setup lang="ts">
// 流水线页（原型页二，spec #99/#105 定稿）：跨项目流水线列表——筛选 Chips
// （全部/进行中/成功/失败/超时取消，含计数，P2 裁定口径）+ 卡片/列表双视图
// （P6 裁定：默认卡片，切换仅会话内保持）+ 排序 + 行内动作 + 收藏入口。
//
// 数据：
// - 清单 `GET /pipelines`（契约票 #105，P1 裁定——服务端权威清单，替代
//   探测凑数）；清单失败整页报错 + 重试（既有事实态纪律，不做探测回退）。
// - 每行调统计端点 `GET …/stats?window=20`（契约票 #102）：成功率/
//   构建总数/最近一条构建由服务端聚合；窗口内无终态构建时 success_rate /
//   avg_duration_ms 为 null → 成功率显示「—」。
// - 进度（P3 裁定）：最近构建为 running 的行走既有构建详情端点取阶段/任务
//   态，进度 = 当前 attempt 已落定任务数 / 任务总数（双层进度条）；排队未
//   开始与非运行行显示「—」。卡片/列表统计中的耗时直接消费 stats.avg_duration_ms，
//   窗口内无可测终态样本时显示「—」。
// - 收藏（票 #104 W8 裁定，入口随本票落地）：`GET/PUT/DELETE
//   /user/pipeline-favorites`；星标切换，失败 toast 行内报错。
// - 轻轮询（5s）：仅对最近构建为排队/运行中的行重取统计与进度，mock 动态
//   构建生命周期在页面上「活」起来（触发后无需手动刷新）。
//
// 行内动作按最近构建状态映射：运行中 → 终止、排队 → 取消（红）；失败 → 重试
// （橙）；其余 → 运行（蓝），走既有 cancel / rerun / trigger API。
// 顶栏搜索（`?q=`）按流水线/项目名过滤。

import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useI18n } from 'vue-i18n'
import {
  NAlert,
  NDropdown,
  NEmpty,
  NSelect,
  NSkeleton,
  useMessage,
} from 'naive-ui'

import { buildsApi, favoritesApi, pipelinesApi, projectsApi } from '@/api/client'
import { describeActionError, describeSubmitError } from '@/api/errors'
import PipelineCreateDialog from '@/components/PipelineCreateDialog.vue'
import { useAuthStore } from '@/stores/auth'
import { formatDuration, relativeAge, relativeAgeKey, settledPercent, statusBadgeClass } from '@/utils/format'
import { pipelineRowActionFor, runPipelineRowAction } from '@/utils/pipelineAction'
import type { BuildDetailResponse, LatestBuildRef, ProjectResponse } from '@/api/types'

const emit = defineEmits<{
  'pipeline-create-availability': [available: boolean]
}>()
const { t } = useI18n()
const route = useRoute()
const router = useRouter()
const message = useMessage()
const auth = useAuthStore()
const manageableProjects = ref<ProjectResponse[]>([])
const creationPermissionStatus = ref<'idle' | 'loading' | 'ready' | 'error'>('idle')
const creationPermissionError = ref('')
let creationPermissionRequestSequence = 0

async function reloadCreationPermission(): Promise<void> {
  const sequence = ++creationPermissionRequestSequence
  manageableProjects.value = []
  creationPermissionError.value = ''
  if (route.name !== 'pipelines') {
    creationPermissionStatus.value = 'idle'
    return
  }
  creationPermissionStatus.value = 'loading'
  try {
    const result = await projectsApi.list({ permission: 'admin' })
    if (sequence !== creationPermissionRequestSequence) return
    manageableProjects.value = result
    creationPermissionStatus.value = 'ready'
  } catch (err) {
    if (sequence !== creationPermissionRequestSequence) return
    creationPermissionError.value = describeSubmitError(err)
    creationPermissionStatus.value = 'error'
  }
}

watch(
  [() => route.name, () => auth.user?.username, () => auth.user?.isAdmin],
  reloadCreationPermission,
  { immediate: true },
)
const canCreatePipeline = computed(() =>
  creationPermissionStatus.value === 'ready'
  && (auth.user?.isAdmin === true || manageableProjects.value.length > 0),
)

watch(canCreatePipeline, available => emit('pipeline-create-availability', available), {
  immediate: true,
})

/** 统计窗口（服务端聚合口径，契约票 #102）。 */
const WINDOW = 20
/** 活跃行轻轮询间隔（排队/运行中行重取统计与进度）。 */
const POLL_MS = 5000

interface PipelineRow {
  project: string
  pipeline: string
  /** 最近一条构建（stats 端点 latest_build，任意状态）；从未运行为 null。 */
  latest: LatestBuildRef | null
  /** 该 pipeline 构建总数（服务端统计，不受窗口限制）。 */
  total: number
  /** 窗口内终态成功率（服务端一位小数；无终态为 null → 「—」）。 */
  rate: string | null
  /** 最近构建当前任务进度（0–100 整数；详情不可得为 null → 「—」）。 */
  progress: number | null
  /** 当前构建耗时（运行中/失败卡片展示）。 */
  currentDurationMs: number | null
  /** 当前任务（运行中/失败卡片展示）。 */
  currentStep: string | null
  /** 统计窗口内终态构建平均耗时（服务端聚合；无样本为 null）。 */
  avgDurationMs: number | null
}

interface LiveBuildInfo {
  progress: number | null
  currentDurationMs: number | null
  currentStep: string | null
}

const rows = ref<PipelineRow[]>([])
const loading = ref(true)
const loadError = ref('')

/** 动作进行中（按行标记，按钮转圈/禁用）。 */
const actingKey = ref('')

type ChipKey = 'all' | 'active' | 'success' | 'failed' | 'ended' | 'never'
const activeChip = computed<ChipKey>({
  get: () => {
    const status = route.query.status
    return status === 'active' || status === 'success' || status === 'failed' || status === 'ended' || status === 'never' ? status : 'all'
  },
  set: status => { void router.replace({ query: { ...route.query, status: status === 'all' ? undefined : status } }) },
})
type SortKey = 'recent' | 'name'
const sortKey = computed<SortKey>(() => route.query.sort === 'name' ? 'name' : 'recent')
/** 来源 URL 携带列表状态，创建返回不丢筛选/视图；不落 localStorage。 */
const viewMode = computed<'list' | 'cards'>({
  get: () => route.query.view === 'list' ? 'list' : 'cards',
  set: view => { void router.replace({ query: { ...route.query, view: view === 'cards' ? undefined : view } }) },
})
type OrganizationMode = 'grouped' | 'flat'

function queryProjectValues(value: string | (string | null)[] | null | undefined): string[] {
  const values = Array.isArray(value) ? value : value == null ? [] : value.split(',')
  return [...new Set(values.filter((item): item is string => item != null).map((item) => item.trim()).filter(Boolean))].sort((a, b) => a.localeCompare(b))
}

const selectedProjects = computed(() => queryProjectValues(route.query.project))
const organizationMode = computed<OrganizationMode>(() =>
  route.query.group === 'flat' ? 'flat' : 'grouped',
)
const collapsedProjects = ref(new Set<string>())

/** 当前用户收藏的 (project, pipeline) 集合（票 #104 W8 契约；加载失败非致命）。 */
const favoriteKeys = ref(new Set<string>())

/** 顶栏搜索（`?q=`，App 壳写入）。 */
const searchQuery = computed(() => (typeof route.query.q === 'string' ? route.query.q.trim() : ''))

const rowKeyOf = (row: { project: string; pipeline: string }): string => `${row.project}/${row.pipeline}`

/** 活跃行轻轮询间隔（排队/运行中行重取统计与进度）。 */
let pollTimer: ReturnType<typeof setInterval> | null = null

onMounted(() => {
  void load()
  pollTimer = setInterval(() => {
    void refreshLiveRows()
  }, POLL_MS)
})

onBeforeUnmount(() => {
  if (pollTimer != null) clearInterval(pollTimer)
  pollTimer = null
  ++creationPermissionRequestSequence
  emit('pipeline-create-availability', false)
})

async function load(): Promise<void> {
  loading.value = true
  loadError.value = ''
  try {
    const list = await pipelinesApi.list()

    // 收藏集合（非致命：失败仅星标态不可见，可重进页面恢复）。
    void loadFavorites()

    const loaded = await Promise.all(list.items.map((item) => loadRow(item)))
    rows.value = sortRows(loaded)
  } catch (err) {
    rows.value = []
    loadError.value = describeSubmitError(err)
  } finally {
    loading.value = false
  }
}

async function loadFavorites(): Promise<void> {
  try {
    favoriteKeys.value = new Set((await favoritesApi.list()).map((f) => rowKeyOf(f)))
  } catch {
    // 星标态非致命数据：失败不拖垮清单，星标视为未收藏。
    favoriteKeys.value = new Set()
  }
}

// ===== 全局新建流水线选择器（票 #118）=====

const createOpen = computed(() => route.name === 'pipelines' && route.query.create === '1')

/** 单条流水线 → 行数据；统计不可见（404）或权限不足（403）按「未运行」行展示。 */
async function loadRow(item: { project: string; pipeline: string }): Promise<PipelineRow> {
  try {
    const stats = await pipelinesApi.stats(item.project, item.pipeline, WINDOW)
    const latest = stats.latest_build
    return {
      project: item.project,
      pipeline: item.pipeline,
      latest,
      total: stats.total_builds,
      rate: stats.success_rate != null ? `${stats.success_rate}%` : null,
      ...(await liveBuildInfoFor(item, latest)),
      avgDurationMs: stats.avg_duration_ms,
    }
  } catch {
    return {
      project: item.project,
      pipeline: item.pipeline,
      latest: null,
      total: 0,
      rate: null,
      progress: null,
      currentDurationMs: null,
      currentStep: null,
      avgDurationMs: null,
    }
  }
}

/** 运行中/失败构建的当前信息：进度、耗时和当前任务都来自同一份构建详情。
 * 排队未开始/其他终态/详情不可得 → null（不造假）。 */
async function liveBuildInfoFor(
  item: { project: string; pipeline: string },
  latest: LatestBuildRef | null,
): Promise<LiveBuildInfo> {
  if (latest?.status !== 'running' && latest?.status !== 'failed') {
    return { progress: null, currentDurationMs: null, currentStep: null }
  }
  try {
    const detail = await buildsApi.detail(item.project, item.pipeline, latest.number)
    return liveBuildInfoOfDetail(detail)
  } catch {
    return { progress: null, currentDurationMs: null, currentStep: null }
  }
}

function liveBuildInfoOfDetail(detail: BuildDetailResponse): LiveBuildInfo {
  // 运行中沿用构建详情的 settledPercent；失败构建只统计成功任务，
  // 不把失败任务本身计入进度，避免失败构建看起来已经 100% 完成。
  const jobs = detail.stages.flatMap((stage) =>
    stage.jobs
      .filter((job) => job.attempt === detail.attempt)
      .map((job) => ({ stage, job })),
  )
  const current =
    jobs.find(({ job }) => job.status === 'running') ??
    jobs.find(({ job }) => job.status === 'failed')
  return {
    progress:
      detail.status === 'failed'
        ? jobs.length === 0
          ? null
          : Math.round((jobs.filter(({ job }) => job.status === 'succeeded').length / jobs.length) * 100)
        : settledPercent(jobs.map(({ job }) => job)),
    currentDurationMs: detail.elapsed_ms,
    currentStep:
      current == null
        ? null
        : current.stage.name === current.job.name
          ? current.job.name
          : `${current.stage.name} / ${current.job.name}`,
  }
}

/** 轻轮询：仅重取最近构建为排队/运行中的行（统计 + 进度），其余不动。 */
async function refreshLiveRows(): Promise<void> {
  if (loading.value) return
  const live = new Map<string, PipelineRow>()
  for (const row of rows.value) {
    if (row.latest?.status === 'queued' || row.latest?.status === 'running') {
      live.set(rowKeyOf(row), row)
    }
  }
  if (live.size === 0) return
  const fresh = await Promise.all([...live.values()].map((row) => loadRow(row)))
  // 统计取不到（瞬时失败）的行不回写——构建不会凭空消失，避免把在跑行
  // 错误翻成「未运行」；下一轮轮询自会修正。
  const freshByKey = new Map<string, PipelineRow>()
  for (const row of fresh) {
    if (row.latest != null) freshByKey.set(rowKeyOf(row), row)
  }
  if (freshByKey.size === 0) return
  rows.value = sortRows(rows.value.map((row) => freshByKey.get(rowKeyOf(row)) ?? row))
}

function sortRows(list: PipelineRow[]): PipelineRow[] {
  const sorted = [...list]
  if (sortKey.value === 'name') {
    sorted.sort((a, b) => `${a.project}/${a.pipeline}`.localeCompare(`${b.project}/${b.pipeline}`))
    return sorted
  }
  const ts = (row: PipelineRow): number =>
    row.latest?.finished_at ?? row.latest?.started_at ?? 0
  sorted.sort((a, b) => ts(b) - ts(a))
  return sorted
}

function changeSort(key: SortKey): void {
  void router.replace({ query: { ...route.query, sort: key === 'recent' ? undefined : key } })
}

function updateProjectFilter(projects: string[] | null): void {
  const values = queryProjectValues(projects)
  void router.replace({
    query: {
      ...route.query,
      project: values.length > 0 ? values : undefined,
    },
  })
}

function updateOrganizationMode(mode: OrganizationMode): void {
  void router.replace({
    query: {
      ...route.query,
      group: mode === 'flat' ? 'flat' : undefined,
    },
  })
}

function toggleProject(project: string): void {
  const next = new Set(collapsedProjects.value)
  if (next.has(project)) next.delete(project)
  else next.add(project)
  collapsedProjects.value = next
}

function isProjectCollapsed(project: string): boolean {
  return collapsedProjects.value.has(project)
}

const sortOptions = computed(() => [
  { label: t('plines.sortRecent'), key: 'recent' as const },
  { label: t('plines.sortName'), key: 'name' as const },
])

// ===== Chips 过滤（计数 + 单选；P2 裁定口径）=====
// 「进行中」含排队（未终态都算在跑）；「超时/取消」单列；「未运行」收留
// latest 为空（零构建/统计不可见）的行——保证
// 全部 = 进行中 + 成功 + 失败 + 超时/取消 + 未运行 计数严格对账。

function chipHit(row: PipelineRow, chip: ChipKey): boolean {
  if (chip === 'all') return true
  const status = row.latest?.status
  if (chip === 'active') return status === 'running' || status === 'queued'
  if (chip === 'failed') return status === 'failed'
  if (chip === 'ended') return status === 'timeout' || status === 'cancelled'
  if (chip === 'never') return status === undefined
  return status === 'succeeded'
}

const chipCounts = computed<Record<ChipKey, number>>(() => {
  const counts: Record<ChipKey, number> = {
    all: rows.value.length,
    active: 0,
    success: 0,
    failed: 0,
    ended: 0,
    never: 0,
  }
  for (const row of rows.value) {
    if (chipHit(row, 'active')) counts.active += 1
    if (chipHit(row, 'success')) counts.success += 1
    if (chipHit(row, 'failed')) counts.failed += 1
    if (chipHit(row, 'ended')) counts.ended += 1
    if (chipHit(row, 'never')) counts.never += 1
  }
  return counts
})

const chipDefs = computed<{ key: ChipKey; label: string }[]>(() => [
  { key: 'all', label: t('plines.chipAll') },
  { key: 'active', label: t('plines.chipActive') },
  { key: 'success', label: t('plines.chipSuccess') },
  { key: 'failed', label: t('plines.chipFailed') },
  { key: 'ended', label: t('plines.chipEnded') },
  { key: 'never', label: t('plines.chipNever') },
])

const visibleRows = computed(() => {
  const q = searchQuery.value.toLowerCase()
  const projects = new Set(selectedProjects.value)
  return sortRows(rows.value.filter((row) => {
    if (!chipHit(row, activeChip.value)) return false
    if (projects.size > 0 && !projects.has(row.project)) return false
    if (q === '') return true
    return (
      row.pipeline.toLowerCase().includes(q) || row.project.toLowerCase().includes(q)
    )
  }))
})

interface PipelineGroup {
  project: string
  rows: PipelineRow[]
  activeCount: number
}

const projectOptions = computed(() => {
  const projects = new Set(rows.value.map((row) => row.project))
  return [...projects]
    .sort((a, b) => a.localeCompare(b))
    .map((project) => ({ label: project, value: project }))
})

const projectFilterWidth = computed(() => {
  const selectedTextLength = selectedProjects.value.reduce((total, project) => total + project.length, 0)
  const separatorLength = Math.max(0, selectedProjects.value.length - 1) * 2
  const contentWidth = 132 + (selectedTextLength + separatorLength) * 7
  return `${Math.min(420, Math.max(220, contentWidth))}px`
})

const projectGroups = computed<PipelineGroup[]>(() => {
  const groups = new Map<string, PipelineRow[]>()
  for (const row of visibleRows.value) {
    const group = groups.get(row.project) ?? []
    group.push(row)
    groups.set(row.project, group)
  }
  return [...groups.entries()]
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([project, groupRows]) => ({
      project,
      rows: groupRows,
      activeCount: groupRows.filter((row) => chipHit(row, 'active')).length,
    }))
})

const displayGroups = computed<PipelineGroup[]>(() =>
  organizationMode.value === 'grouped'
    ? projectGroups.value
    : [{
        project: '',
        rows: visibleRows.value,
        activeCount: visibleRows.value.filter((row) => chipHit(row, 'active')).length,
      }],
)

// ===== 展示形态 =====

function statusLabel(status: string | undefined): string {
  return status === undefined ? t('plines.noRun') : t(`buildStatus.${status}`)
}

function isLiveStatus(status: string | undefined): boolean {
  return status === 'running' || status === 'queued'
}

function triggerLabel(row: PipelineRow): string {
  return row.latest ? t(`triggerSource.${row.latest.trigger}`) : '—'
}

function currentStepLabel(row: PipelineRow): string {
  return row.currentStep ?? '—'
}

function latestRunText(row: PipelineRow): string {
  if (!row.latest) return t('plines.noRun')
  const age = relativeAge(row.latest.finished_at ?? row.latest.started_at)
  return `#${row.latest.number} · ${t(relativeAgeKey(age), { n: age.n })}`
}

// ===== 收藏（票 #104 W8 契约；入口随本票落地）=====

function isFavorite(row: PipelineRow): boolean {
  return favoriteKeys.value.has(rowKeyOf(row))
}

async function toggleFavorite(row: PipelineRow): Promise<void> {
  const key = rowKeyOf(row)
  const removing = favoriteKeys.value.has(key)
  try {
    if (removing) {
      await favoritesApi.remove(row.project, row.pipeline)
      const next = new Set(favoriteKeys.value)
      next.delete(key)
      favoriteKeys.value = next
      message.success(t('plines.favoriteRemoved'))
    } else {
      await favoritesApi.add(row.project, row.pipeline)
      favoriteKeys.value = new Set(favoriteKeys.value).add(key)
      message.success(t('plines.favoriteAdded'))
    }
  } catch (err) {
    message.error(describeActionError(err))
  }
}

interface RowAction {
  label: string
  cls: string
  run: (row: PipelineRow) => Promise<void>
}

/** 最近构建状态 → 行内动作（终止/取消/重试/运行，原型红/橙/蓝；映射与执行走
 *  utils/pipelineAction 单一缝，与项目详情共用）。 */
function actionFor(row: PipelineRow): RowAction {
  const action = pipelineRowActionFor(row.latest?.status)
  return {
    label: t(action.labelKey),
    cls: action.cls,
    run: async (r) => {
      const toast = await runPipelineRowAction(action.kind, {
        project: r.project,
        pipeline: r.pipeline,
        latest: r.latest,
      })
      message.success(toast.key === 'plines.triggered' ? t(toast.key, toast.params) : t(toast.key))
    },
  }
}

async function runAction(row: PipelineRow): Promise<void> {
  const key = rowKeyOf(row)
  if (actingKey.value === key) return
  actingKey.value = key
  try {
    await actionFor(row).run(row)
    // 动作落定后刷新该行（状态/计数/进度就近更新）。
    const fresh = await loadRow(row)
    rows.value = sortRows(rows.value.map((r) => (rowKeyOf(r) === key ? fresh : r)))
  } catch (err) {
    message.error(describeActionError(err))
  } finally {
    actingKey.value = ''
  }
}

function openPipeline(row: PipelineRow): void {
  void router.push({
    name: 'build-list',
    params: { name: row.project, pipeline: row.pipeline },
  })
}

const hasAny = computed(() => rows.value.length > 0)

const pipelineScrollbar = ref<HTMLElement | null>(null)
const pipelineGroupsScroll = ref<HTMLElement | null>(null)
let syncingHorizontalScroll = false

function syncGroupsScroll(event: Event): void {
  if (syncingHorizontalScroll || pipelineGroupsScroll.value == null) return
  syncingHorizontalScroll = true
  pipelineGroupsScroll.value.scrollLeft = (event.currentTarget as HTMLElement).scrollLeft
  syncingHorizontalScroll = false
}

function syncPipelineScrollbar(event: Event): void {
  if (syncingHorizontalScroll || pipelineScrollbar.value == null) return
  syncingHorizontalScroll = true
  pipelineScrollbar.value.scrollLeft = (event.currentTarget as HTMLElement).scrollLeft
  syncingHorizontalScroll = false
}
</script>

<template>
  <div class="plines-page">
    <n-alert
      v-if="creationPermissionStatus === 'error'"
      type="error"
      role="alert"
      data-testid="pipeline-create-permission-error"
      :title="creationPermissionError"
    >
      <button
        type="button"
        class="btn-outline"
        data-testid="pipeline-create-permission-retry"
        @click="reloadCreationPermission"
      >
        {{ t('plines.retry') }}
      </button>
    </n-alert>

    <n-alert
      v-else-if="creationPermissionStatus === 'ready' && !canCreatePipeline"
      type="info"
      data-testid="pipeline-create-unavailable"
      :title="t('plines.createProjectsEmpty')"
    >
      {{ t('plines.createProjectsEmptyHint') }}
    </n-alert>

    <n-alert
      v-if="loadError"
      type="error"
      :title="loadError"
      role="alert"
      class="plines-error"
    >
      <button type="button" class="btn-outline" data-testid="pipelines-retry" @click="load">
        {{ t('plines.retry') }}
      </button>
    </n-alert>

    <!-- 首载骨架屏（与概览/构建列表同纪律）。 -->
    <div v-if="loading && !loadError" class="plines-skeleton" data-testid="pipelines-skeleton">
      <n-skeleton text :repeat="1" height="32px" class="plines-skeleton-row" />
      <n-skeleton text :repeat="6" height="44px" class="plines-skeleton-row" />
    </div>

    <template v-else-if="!loadError">
      <div v-if="!hasAny" class="plines-empty">
        <n-empty :description="t('plines.empty')">
          <template #extra>
            <p class="form-hint">{{ t('plines.emptyHint') }}</p>
          </template>
        </n-empty>
      </div>

      <template v-else>
        <!-- 工具栏：筛选 Chips + 视图切换 + 排序（原型 toolbar-row）。 -->
        <div class="toolbar-row">
          <div class="filter-chips" role="tablist">
            <button
              v-for="chip in chipDefs"
              :key="chip.key"
              type="button"
              class="chip"
              :class="{ active: activeChip === chip.key }"
              :data-testid="`chip-${chip.key}`"
              @click="activeChip = chip.key"
            >
              {{ chip.label }}
              <span class="count">{{ chipCounts[chip.key] }}</span>
            </button>
          </div>
          <div class="toolbar-right">
            <n-select
              :value="selectedProjects"
              :options="projectOptions"
              multiple
              clearable
              filterable
              size="small"
              class="project-filter"
              :style="{ width: projectFilterWidth }"
              data-testid="project-filter"
              :placeholder="t('plines.projectFilter')"
              @update:value="updateProjectFilter"
            />
            <div class="view-toggle organization-toggle" role="group" :aria-label="t('plines.organizationMode')">
              <button
                type="button"
                class="vt-btn"
                :class="{ active: organizationMode === 'grouped' }"
                data-testid="grouped-view-btn"
                @click="updateOrganizationMode('grouped')"
              >
                {{ t('plines.viewGrouped') }}
              </button>
              <button
                type="button"
                class="vt-btn"
                :class="{ active: organizationMode === 'flat' }"
                data-testid="flat-view-btn"
                @click="updateOrganizationMode('flat')"
              >
                {{ t('plines.viewFlat') }}
              </button>
            </div>
            <div class="view-toggle">
              <button
                type="button"
                class="vt-btn"
                :class="{ active: viewMode === 'list' }"
                data-testid="view-list-btn"
                @click="viewMode = 'list'"
              >
                <svg width="12" height="12" viewBox="0 0 12 12" fill="currentColor" xmlns="http://www.w3.org/2000/svg"><rect x="1" y="1.5" width="10" height="1.6" rx="0.8"/><rect x="1" y="5.2" width="10" height="1.6" rx="0.8"/><rect x="1" y="8.9" width="10" height="1.6" rx="0.8"/></svg>
                {{ t('plines.viewList') }}
              </button>
              <button
                type="button"
                class="vt-btn"
                :class="{ active: viewMode === 'cards' }"
                data-testid="view-cards-btn"
                @click="viewMode = 'cards'"
              >
                <svg width="12" height="12" viewBox="0 0 12 12" fill="currentColor" xmlns="http://www.w3.org/2000/svg"><rect x="1" y="1" width="4.4" height="4.4" rx="1"/><rect x="6.6" y="1" width="4.4" height="4.4" rx="1"/><rect x="1" y="6.6" width="4.4" height="4.4" rx="1"/><rect x="6.6" y="6.6" width="4.4" height="4.4" rx="1"/></svg>
                {{ t('plines.viewCards') }}
              </button>
            </div>
            <n-dropdown :options="sortOptions" trigger="click" @select="(key: SortKey) => changeSort(key)">
              <button type="button" class="sort-btn" data-testid="sort-btn">
                {{ t('plines.sort') }}
                <svg width="10" height="10" viewBox="0 0 10 10" fill="none" stroke="currentColor" stroke-width="1.5" xmlns="http://www.w3.org/2000/svg"><path d="M2 3.5 L5 6.5 L8 3.5"/></svg>
              </button>
            </n-dropdown>
          </div>
        </div>

        <n-empty
          v-if="visibleRows.length === 0"
          class="plines-filter-empty"
          :description="t('plines.filterEmpty')"
          data-testid="pipelines-filter-empty"
        />
        <template v-else>
        <div
          v-if="viewMode === 'cards'"
          ref="pipelineScrollbar"
          class="pipeline-scrollbar"
          aria-label="pipeline cards horizontal scrollbar"
          @scroll="syncGroupsScroll"
        >
          <div class="pipeline-scrollbar-content" aria-hidden="true" />
        </div>
        <div
          ref="pipelineGroupsScroll"
          class="pipeline-groups-scroll"
          :class="{ 'pipeline-groups-scroll-cards': viewMode === 'cards' }"
          @scroll="syncPipelineScrollbar"
        >
        <template v-for="group in displayGroups" :key="group.project || 'all'">
          <section class="project-group" :class="{ 'project-group-flat': organizationMode === 'flat' }">
            <header
              v-if="organizationMode === 'grouped'"
              class="project-group-head"
              :data-testid="`project-group-head-${group.project}`"
              @click="toggleProject(group.project)"
            >
              <div>
                <h2>{{ group.project }}</h2>
                <span>{{ t('plines.projectSummary', { total: group.rows.length, active: group.activeCount }) }}</span>
              </div>
              <button
                type="button"
                class="project-group-toggle"
                :aria-expanded="!isProjectCollapsed(group.project)"
                :aria-label="isProjectCollapsed(group.project) ? t('plines.expandProject') : t('plines.collapseProject')"
                :title="isProjectCollapsed(group.project) ? t('plines.expandProject') : t('plines.collapseProject')"
                :data-testid="`project-toggle-${group.project}`"
                @click.stop="toggleProject(group.project)"
              >
                <svg
                  class="project-group-toggle-icon"
                  :class="{ collapsed: isProjectCollapsed(group.project) }"
                  width="14"
                  height="14"
                  viewBox="0 0 14 14"
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.75"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  aria-hidden="true"
                >
                  <path d="m4 5.25 3 3.5 3-3.5" />
                </svg>
              </button>
            </header>

          <div v-if="organizationMode === 'flat' || !isProjectCollapsed(group.project)" class="project-group-body">
        <!-- 列表视图（原型 pipe-table）。 -->
        <section v-if="viewMode === 'list'" class="sisy-card pipe-table" aria-label="pipeline list">
          <div class="pipe-thead">
            <span class="pc-fav" />
            <span class="pc-name">{{ t('plines.colPipeline') }}</span>
            <span class="pc-status">{{ t('plines.colStatus') }}</span>
            <span class="pc-progress">{{ t('plines.colProgress') }}</span>
            <span class="pc-rate">{{ t('plines.colRate') }}</span>
              <span class="pc-avg">{{ t('plines.avgDuration') }}</span>
            <span class="pc-trigger">{{ t('plines.colTrigger') }}</span>
            <span class="pc-action" />
          </div>
          <div class="pipe-tbody">
            <div v-for="row in group.rows" :key="rowKeyOf(row)" class="pipe-row">
              <div class="pc-fav">
                <button
                  type="button"
                  class="fav-btn"
                  :class="{ active: isFavorite(row) }"
                  :title="isFavorite(row) ? t('plines.favoriteRemove') : t('plines.favoriteAdd')"
                  :data-testid="`fav-${rowKeyOf(row)}`"
                  @click="toggleFavorite(row)"
                >
                  <svg width="14" height="14" viewBox="0 0 24 24" :fill="isFavorite(row) ? 'currentColor' : 'none'" stroke="currentColor" stroke-width="2" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg"><path d="M12 2.5l2.9 6 6.6.9-4.8 4.6 1.2 6.5-5.9-3.2-5.9 3.2 1.2-6.5L2.5 9.4l6.6-.9z"/></svg>
                </button>
              </div>
              <button type="button" class="pc-name" @click="openPipeline(row)">
                <span class="n">{{ row.pipeline }}</span>
                <span class="r">{{ row.project }} · {{ t('plines.latestRun') }} {{ latestRunText(row) }}</span>
              </button>
              <div class="pc-status">
                <span
                  class="badge"
                  :class="[
                    statusBadgeClass(row.latest?.status ?? ''),
                    {
                      'badge-live': isLiveStatus(row.latest?.status),
                      'badge-live-running': row.latest?.status === 'running',
                      'badge-live-queued': row.latest?.status === 'queued',
                    },
                  ]"
                >
                  <span v-if="row.latest?.status === 'running'" class="status-live-indicator" aria-hidden="true" />
                  <svg v-else-if="row.latest?.status === 'queued'" class="status-live-hourglass" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                    <path d="M6 3h12M6 21h12M7 3c0 4 2 6 5 9-3 3-5 5-5 9M17 3c0 4-2 6-5 9 3 3 5 5 5 9" />
                  </svg>
                  {{ statusLabel(row.latest?.status) }}
                </span>
              </div>
              <div class="pc-progress">
                <div v-if="row.progress != null" class="usage-row">
                  <div class="track">
                    <div
                      class="fill"
                      :class="{
                        'progress-fill-live': row.latest?.status === 'running',
                        'progress-fill-failed': row.latest?.status === 'failed',
                      }"
                      :style="{ width: `${row.progress}%` }"
                    />
                  </div>
                  <span class="pct">{{ row.progress }}%</span>
                </div>
                <span v-else class="pct-none">—</span>
              </div>
              <span class="pc-rate">{{ row.rate ?? '—' }}</span>
              <span class="pc-avg">{{ row.avgDurationMs != null ? formatDuration(row.avgDurationMs) : '—' }}</span>
              <span class="pc-trigger">{{ triggerLabel(row) }}</span>
              <div class="pc-action">
                <button
                  type="button"
                  class="btn-outline"
                  :class="actionFor(row).cls"
                  :disabled="actingKey === rowKeyOf(row)"
                  @click="runAction(row)"
                >
                  {{ actionFor(row).label }}
                </button>
              </div>
            </div>
          </div>
        </section>

        <!-- 卡片视图（固定卡片尺寸，至少 3 列；窄屏通过横向滚动查看）。 -->
        <section v-else class="cards-view" aria-label="pipeline cards">
          <article
            v-for="row in group.rows"
            :key="rowKeyOf(row)"
            class="p-card p-card-clickable"
            role="link"
            tabindex="0"
            :aria-label="`${row.project}/${row.pipeline}`"
            @click="openPipeline(row)"
            @keydown.enter.prevent="openPipeline(row)"
            @keydown.space.prevent="openPipeline(row)"
          >
            <div class="p-card-head">
              <div class="p-card-title">
                <button
                  type="button"
                  class="fav-btn"
                  :class="{ active: isFavorite(row) }"
                  :title="isFavorite(row) ? t('plines.favoriteRemove') : t('plines.favoriteAdd')"
                  :data-testid="`fav-${rowKeyOf(row)}`"
                  @click.stop="toggleFavorite(row)"
                >
                  <svg width="14" height="14" viewBox="0 0 24 24" :fill="isFavorite(row) ? 'currentColor' : 'none'" stroke="currentColor" stroke-width="2" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg"><path d="M12 2.5l2.9 6 6.6.9-4.8 4.6 1.2 6.5-5.9-3.2-5.9 3.2 1.2-6.5L2.5 9.4l6.6-.9z"/></svg>
                </button>
                <div class="p-card-identity">
                  <span class="p-card-project">{{ row.project }}</span>
                  <span class="p-card-identity-separator" aria-hidden="true">/</span>
                  <button type="button" class="p-card-name" @click.stop="openPipeline(row)">{{ row.pipeline }}</button>
                </div>
              </div>
              <span
                class="badge"
                :class="[
                  statusBadgeClass(row.latest?.status ?? ''),
                  {
                    'badge-live': isLiveStatus(row.latest?.status),
                    'badge-live-running': row.latest?.status === 'running',
                    'badge-live-queued': row.latest?.status === 'queued',
                  },
                ]"
              >
                <span v-if="row.latest?.status === 'running'" class="status-live-indicator" aria-hidden="true" />
                <svg v-else-if="row.latest?.status === 'queued'" class="status-live-hourglass" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                  <path d="M6 3h12M6 21h12M7 3c0 4 2 6 5 9-3 3-5 5-5 9M17 3c0 4-2 6-5 9 3 3 5 5 5 9" />
                </svg>
                {{ statusLabel(row.latest?.status) }}
              </span>
            </div>
          <div v-if="row.latest?.status !== 'running' && row.latest?.status !== 'failed'" class="p-card-sub">
              {{ t('plines.latestRun') }} {{ latestRunText(row) }}
            </div>
            <div
              v-if="row.latest?.status === 'running' || row.latest?.status === 'failed'"
              class="p-card-progress p-card-live"
              :class="{
                'p-card-live-failed': row.latest?.status === 'failed',
                'p-card-live-running': row.latest?.status === 'running',
              }"
              data-testid="p-card-live"
            >
              <div class="p-card-live-progress">
                <div class="usage-row">
                  <div class="track">
                    <div
                      v-if="row.progress != null"
                      class="fill"
                      :class="{
                        'progress-fill-live': row.latest?.status === 'running',
                        'progress-fill-failed': row.latest?.status === 'failed',
                      }"
                      :style="{ width: `${row.progress}%` }"
                    />
                  </div>
                  <span class="pct">{{ row.progress != null ? `${row.progress}%` : '—' }}</span>
                </div>
              </div>
              <div class="p-card-live-details">
                <div class="live-detail" data-testid="p-card-current-duration">
                  <span class="live-label">{{ t('plines.currentDuration') }}</span>
                  <strong>{{ row.currentDurationMs != null ? formatDuration(row.currentDurationMs) : '—' }}</strong>
                </div>
                <div class="live-detail live-detail-step" data-testid="p-card-current-step">
                  <span class="live-label">{{ t('plines.currentStep') }}</span>
                  <strong>{{ currentStepLabel(row) }}</strong>
                </div>
              </div>
            </div>
            <div v-else-if="row.progress != null" class="p-card-progress">
              <div class="usage-row">
                <div class="track">
                  <div class="fill" :style="{ width: `${row.progress}%` }" />
                </div>
                <span class="pct">{{ row.progress }}%</span>
              </div>
            </div>
            <div v-if="row.latest?.status !== 'running' && row.latest?.status !== 'failed'" class="p-card-stats">
              <div class="p-stat">
                <span class="l">{{ t('plines.colRate') }}</span>
                <span class="v">{{ row.rate ?? '—' }}</span>
              </div>
              <div class="p-stat">
                <span class="l">{{ t('plines.avgDuration') }}</span>
                <span class="v">{{ row.avgDurationMs != null ? formatDuration(row.avgDurationMs) : '—' }}</span>
              </div>
              <div class="p-stat">
                <span class="l">{{ t('plines.colTrigger') }}</span>
                <span class="v">{{ triggerLabel(row) }}</span>
              </div>
            </div>
            <div class="p-card-foot">
              <span class="trigger-tag">{{ t('plines.totalBuilds', { n: row.total }) }}</span>
              <button
                type="button"
                class="btn-outline"
                :class="actionFor(row).cls"
                :disabled="actingKey === rowKeyOf(row)"
                @click.stop="runAction(row)"
              >
                {{ actionFor(row).label }}
              </button>
            </div>
          </article>
        </section>
          </div>
          </section>
          </template>
        </div>
        </template>

        <p class="form-hint plines-hint">{{ t('plines.statsHint') }}</p>
      </template>
    </template>

    <PipelineCreateDialog
      v-if="creationPermissionStatus === 'ready'"
      :show="createOpen"
      :initial-manageable-projects="manageableProjects"
    />
  </div>
</template>

<style scoped>
.plines-page {
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.plines-error {
  margin-bottom: 4px;
}

.plines-error button {
  margin-top: 8px;
}

.plines-skeleton {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.plines-skeleton-row {
  width: 100%;
}

.plines-empty {
  padding: 48px 0;
}

/* 工具栏（原型 toolbar-row）。 */
.toolbar-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}

.filter-chips {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
}

.chip {
  display: flex;
  align-items: center;
  gap: 6px;
  height: 32px;
  padding: 0 6px 0 12px;
  border-radius: var(--sisy-radius-pill);
  background: var(--sisy-color-surface);
  border: 1px solid var(--sisy-color-border);
  font-family: inherit;
  font-size: 12px;
  font-weight: 500;
  color: var(--sisy-color-text);
  cursor: pointer;
  user-select: none;
  transition: all 0.15s;
}

.chip .count {
  display: flex;
  align-items: center;
  justify-content: center;
  min-width: 22px;
  height: 18px;
  padding: 0 5px;
  border-radius: var(--sisy-radius-pill);
  background: var(--sisy-color-bg);
  font-size: 11px;
  color: var(--sisy-color-text-secondary);
}

.chip:hover {
  border-color: var(--sisy-color-text-tertiary);
}

.chip.active {
  background: var(--sisy-color-primary);
  border-color: var(--sisy-color-primary);
  color: #ffffff;
}

.chip.active .count {
  background: rgba(255, 255, 255, 0.22);
  color: #ffffff;
}

.toolbar-right {
  display: flex;
  align-items: center;
  gap: 12px;
  min-width: 0;
  flex-wrap: wrap;
  justify-content: flex-end;
}

.project-filter {
  width: 220px;
}

:deep(.project-filter .n-base-selection-tags) {
  flex-wrap: nowrap;
  overflow-x: auto;
  scrollbar-width: none;
}

:deep(.project-filter .n-base-selection-tags::-webkit-scrollbar) {
  display: none;
}

:deep(.project-filter .n-base-selection-tag) {
  flex-shrink: 0;
}

.organization-toggle {
  flex-shrink: 0;
}

.project-group {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.project-group + .project-group {
  margin-top: 8px;
}

.project-group-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  min-height: 48px;
  padding: 10px 16px;
  border: 1px solid var(--sisy-color-border);
  border-radius: var(--sisy-radius);
  background: var(--sisy-color-surface);
  cursor: pointer;
  transition: border-color 120ms ease, background-color 120ms ease;
}

.project-group-head:hover {
  border-color: var(--sisy-color-primary);
  background: var(--sisy-color-primary-soft);
}

.project-group-head h2 {
  margin: 0;
  color: var(--sisy-color-text);
  font-size: 15px;
  font-weight: 700;
}

.project-group-head span {
  color: var(--sisy-color-text-secondary);
  font-size: 12px;
}

.project-group-toggle {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
  width: 28px;
  height: 28px;
  padding: 0;
  border: none;
  border-radius: 50%;
  background: none;
  color: var(--sisy-color-primary);
  cursor: pointer;
  font-family: inherit;
  transition: background-color 120ms ease, color 120ms ease;
}

.project-group-toggle:hover {
  background: var(--sisy-color-primary-soft);
  color: var(--sisy-color-primary-hover);
}

.project-group-toggle-icon {
  transition: transform 160ms ease;
}

.project-group-toggle-icon.collapsed {
  transform: rotate(-90deg);
}

.project-group-body {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

/* Keep grouped content visually subordinate to its project heading. */
.project-group:not(.project-group-flat) .project-group-body {
  margin-inline: 12px;
  padding-inline-start: 12px;
  border-inline-start: 2px solid var(--sisy-color-border-light);
}

.project-group-flat {
  gap: 0;
}

.plines-filter-empty {
  padding: 36px 0;
}

.view-toggle {
  display: flex;
  background: var(--sisy-color-surface);
  border: 1px solid var(--sisy-color-border);
  border-radius: var(--sisy-radius);
  padding: 3px;
  gap: 2px;
}

.vt-btn {
  display: flex;
  align-items: center;
  gap: 6px;
  height: 26px;
  padding: 0 12px;
  border: none;
  border-radius: var(--sisy-radius-small);
  background: none;
  font-family: inherit;
  font-size: 12px;
  font-weight: 500;
  color: var(--sisy-color-text-secondary);
  cursor: pointer;
  user-select: none;
  transition: all 0.15s;
}

.vt-btn.active {
  background: var(--sisy-color-primary);
  color: #ffffff;
}

.sort-btn {
  display: flex;
  align-items: center;
  gap: 6px;
  height: 32px;
  padding: 0 12px;
  background: var(--sisy-color-surface);
  border: 1px solid var(--sisy-color-border);
  border-radius: var(--sisy-radius);
  font-family: inherit;
  font-size: 12px;
  font-weight: 500;
  color: var(--sisy-color-text);
  cursor: pointer;
  user-select: none;
  transition: border-color 0.15s;
}

.sort-btn:hover {
  border-color: var(--sisy-color-text-tertiary);
}

.sort-btn svg {
  color: var(--sisy-color-text-secondary);
}

/* 收藏星标（票 #104 W8 入口）。 */
.fav-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 28px;
  height: 28px;
  border: none;
  border-radius: var(--sisy-radius-small);
  background: none;
  padding: 0;
  color: var(--sisy-color-text-tertiary);
  cursor: pointer;
  transition: color 0.15s, background 0.15s;
}

.fav-btn:hover {
  color: var(--sisy-color-warning);
  background: var(--sisy-color-bg);
}

.fav-btn.active {
  color: var(--sisy-color-warning);
}

/* 列表视图（原型 pipe-table）。 */
.pipe-table {
  min-height: 0;
  border-bottom-left-radius: 0;
  border-bottom-right-radius: 0;
}

.pipe-thead {
  display: flex;
  align-items: center;
  column-gap: 32px;
  padding: 0 28px;
  height: 44px;
  border-bottom: 1px solid var(--sisy-color-border);
  flex-shrink: 0;
}

.pipe-thead span {
  font-size: 12px;
  font-weight: 500;
  color: var(--sisy-color-text-secondary);
}

.pipe-tbody {
  display: flex;
  flex-direction: column;
}

.pipe-row {
  display: flex;
  align-items: center;
  column-gap: 32px;
  padding: 0 28px;
  min-height: 64px;
  border-bottom: 1px solid var(--sisy-color-border-light);
  transition: background 0.15s, box-shadow 0.15s;
}

.pipe-row:last-child {
  border-bottom: none;
}

.pipe-row:hover,
.pipe-row:focus-within {
  position: relative;
  z-index: 1;
  background: var(--sisy-color-surface);
  box-shadow: inset 0 0 0 1px var(--sisy-color-primary), 0 4px 16px rgba(0, 0, 0, 0.06);
}

.pc-fav {
  width: 48px;
  flex-shrink: 0;
  display: flex;
}

.pc-name {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 8px;
  border: none;
  background: none;
  padding: 0;
  cursor: pointer;
  text-align: left;
  font-family: inherit;
  padding-inline: 4px;
}

.pc-name .n {
  font-size: 15px;
  font-weight: 700;
  color: var(--sisy-color-text);
}

.pc-name:hover .n {
  color: var(--sisy-color-primary);
}

.pc-name .r {
  font-size: 11px;
  color: var(--sisy-color-text-secondary);
}

.pc-status {
  width: 90px;
  display: flex;
}

.pc-progress {
  width: 270px;
  display: flex;
  align-items: center;
}

.pc-progress .usage-row {
  width: 100%;
  gap: 12px;
}

.pc-progress .usage-row .track {
  width: 210px;
  height: 11px;
}

.pc-progress .usage-row .pct {
  min-width: 38px;
  font-size: 12px;
  font-weight: 600;
}

.pc-progress .pct-none {
  font-size: 12px;
  color: var(--sisy-color-text-tertiary);
}

.pc-rate,
.pc-avg {
  width: 90px;
  font-size: 13px;
  color: var(--sisy-color-text);
}

.pc-trigger {
  width: 90px;
  font-size: 12px;
  color: var(--sisy-color-text-secondary);
}

.pc-action {
  width: 84px;
  display: flex;
  justify-content: flex-end;
}

.pipe-empty {
  padding: 24px 20px;
}

/* 页面底部提供一条共享横向滚动条，避免用户滚到整页底部才能操作。 */
.pipeline-scrollbar {
  position: fixed;
  left: calc(var(--sisy-sidebar-width, 0px) + 32px);
  right: 32px;
  bottom: 0;
  z-index: 10;
  height: 14px;
  overflow-x: auto;
  overflow-y: hidden;
  background: transparent;
  scrollbar-color: var(--sisy-scrollbar-thumb) var(--sisy-scrollbar-track);
  scrollbar-width: auto;
}

.pipeline-scrollbar::-webkit-scrollbar {
  height: 10px;
}

.pipeline-scrollbar::-webkit-scrollbar-track {
  border: 2px solid transparent;
  border-radius: var(--sisy-radius-pill);
  background: var(--sisy-scrollbar-track);
}

.pipeline-scrollbar::-webkit-scrollbar-thumb {
  min-width: 72px;
  border: 2px solid var(--sisy-scrollbar-track);
  border-radius: var(--sisy-radius-pill);
  background: var(--sisy-scrollbar-thumb);
}

.pipeline-scrollbar::-webkit-scrollbar-thumb:hover {
  background: var(--sisy-scrollbar-thumb-hover);
}

.pipeline-scrollbar::-webkit-scrollbar-thumb:active {
  background: var(--sisy-scrollbar-thumb-active);
}

.pipeline-scrollbar-content {
  width: max(1292px, 100%);
  height: 1px;
}

/* 项目分组共用同一个实际滚动位置；隐藏其原生滚动条，避免出现第二条。 */
.pipeline-groups-scroll {
  min-width: 0;
  overflow-x: auto;
}

.pipeline-groups-scroll-cards {
  scrollbar-width: none;
}

.pipeline-groups-scroll-cards::-webkit-scrollbar {
  display: none;
}

@media (max-width: 767px) {
  .pipeline-scrollbar {
    left: 16px;
    right: 16px;
  }

  .project-group:not(.project-group-flat) .project-group-body {
    margin-inline: 4px;
    padding-inline-start: 8px;
  }
}

/* 卡片视图：固定卡片尺寸，至少保持 3 列；宽屏有空间时继续增加列数。 */
.cards-view {
  display: grid;
  grid-template-columns: repeat(auto-fill, 420px);
  width: max(100%, 1292px);
  min-width: 1292px;
  gap: 16px;
  align-content: start;
}

.p-card {
  width: 420px;
  box-sizing: border-box;
  background: var(--sisy-color-surface);
  border-radius: var(--sisy-radius-card);
  border: 1px solid var(--sisy-color-border);
  padding: 16px;
  min-height: 225px;
  display: flex;
  flex-direction: column;
  gap: 10px;
  transition: border-color 0.15s, box-shadow 0.15s, transform 0.15s;
}

.p-card-clickable {
  cursor: pointer;
}

.p-card-clickable:hover,
.p-card-clickable:focus-visible {
  border-color: var(--sisy-color-primary);
  box-shadow: 0 4px 16px rgba(0, 0, 0, 0.06);
}

.p-card-clickable:focus-visible {
  outline: 2px solid var(--sisy-color-primary);
  outline-offset: 2px;
}

.p-card-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
}

.status-live-indicator {
  display: inline-block;
  width: 14px;
  height: 14px;
  flex: 0 0 14px;
  border: 2px solid currentColor;
  border-right-color: transparent;
  border-radius: 50%;
  animation: pipeline-status-spin 0.72s linear infinite;
  will-change: transform;
}

.status-live-hourglass {
  display: block;
  width: 14px;
  height: 14px;
  flex: 0 0 14px;
  animation: pipeline-hourglass-turn 1.6s ease-in-out infinite;
  transform-origin: center;
  will-change: transform, opacity;
}

.badge-live {
  gap: 6px;
}

.badge-live::before {
  animation: pipeline-status-dot 0.9s ease-in-out infinite;
  will-change: transform, opacity;
}

.badge-live-running {
  animation: pipeline-badge-running 1.4s ease-in-out infinite;
  will-change: box-shadow;
}

.badge-live-queued {
  animation: pipeline-badge-queued 1.8s ease-in-out infinite;
  will-change: box-shadow;
}

@keyframes pipeline-status-spin {
  to { transform: rotate(360deg); }
}

@keyframes pipeline-status-pulse {
  0%, 100% { opacity: 0.45; transform: scale(0.85) rotate(0deg); }
  50% { opacity: 1; transform: scale(1) rotate(180deg); }
}

@keyframes pipeline-status-dot {
  0%, 100% { opacity: 0.45; transform: scale(0.75); }
  50% { opacity: 1; transform: scale(1.35); }
}

@keyframes pipeline-hourglass-turn {
  0%, 20% { opacity: 0.65; transform: rotate(0deg); }
  50% { opacity: 1; transform: rotate(180deg); }
  80%, 100% { opacity: 0.65; transform: rotate(180deg); }
}

@keyframes pipeline-badge-running {
  0%, 100% { box-shadow: 0 0 0 0 rgba(24, 119, 242, 0); }
  50% { box-shadow: 0 0 0 4px rgba(24, 119, 242, 0.16); }
}

@keyframes pipeline-badge-queued {
  0%, 100% { box-shadow: 0 0 0 0 rgba(24, 119, 242, 0); }
  50% { box-shadow: 0 0 0 3px rgba(24, 119, 242, 0.12); }
}

@keyframes pipeline-progress-advance {
  from { transform: translateX(0); }
  to { transform: translateX(322%); }
}

@media (prefers-reduced-motion: reduce) {
  .status-live-indicator {
    animation-duration: 2.4s;
  }

  .status-live-hourglass {
    animation-duration: 3.2s;
  }

  .badge-live::before {
    animation-duration: 2.8s;
  }

  .badge-live-running,
  .badge-live-queued {
    animation-duration: 3s;
  }

  .progress-fill-live {
    transition-duration: 1.2s;
  }

  .progress-fill-live::after {
    animation-duration: 2.4s;
  }
}

.p-card-title {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  min-width: 0;
}

.p-card-identity {
  display: flex;
  align-items: baseline;
  gap: 6px;
  min-width: 0;
}

.p-card-name {
  border: none;
  background: none;
  padding: 0;
  cursor: pointer;
  font-family: inherit;
  min-width: 0;
  overflow: hidden;
  text-align: left;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 18px;
  font-weight: 700;
  line-height: 1.25;
  color: var(--sisy-color-text);
}

.p-card-name:hover {
  color: var(--sisy-color-primary);
}

.p-card-sub {
  min-width: 0;
  font-size: 13px;
  color: var(--sisy-color-text-secondary);
  margin-top: -2px;
  padding-left: 22px;
}

.p-card-project {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--sisy-color-primary);
  font-size: 15px;
  font-weight: 700;
}

.p-card-identity-separator {
  flex-shrink: 0;
  color: var(--sisy-color-text-secondary);
  font-size: 16px;
  font-weight: 500;
}

.p-card-progress {
  margin-top: -6px;
}

.p-card-live {
  display: flex;
  flex-direction: column;
  gap: 10px;
  margin: -2px 0 0;
  padding: 10px;
  border-radius: var(--sisy-radius);
}

.p-card-live-progress {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.p-card-live .usage-row {
  gap: 12px;
}

.p-card-live .usage-row .track {
  width: auto;
  height: 12px;
  min-width: 0;
  flex: 1;
}

.p-card-live .usage-row .fill {
  border-radius: 6px;
}

.progress-fill-live {
  position: relative;
  overflow: hidden;
  transition: width 0.7s cubic-bezier(0.22, 1, 0.36, 1);
}

.progress-fill-live::after {
  content: '';
  position: absolute;
  inset: 0 auto 0 -45%;
  width: 45%;
  background: linear-gradient(90deg, transparent, rgba(255, 255, 255, 0.72), transparent);
  animation: pipeline-progress-advance 1.15s linear infinite;
  will-change: transform;
}

.progress-fill-failed {
  background: var(--sisy-color-danger);
}

.p-card-live-failed .usage-row .fill {
  background: var(--sisy-color-danger);
}

.p-card-live .usage-row .pct {
  min-width: 48px;
  font-size: 15px;
  font-weight: 700;
}

.live-label {
  font-size: 11px;
  color: var(--sisy-color-text-secondary);
}

.p-card-live-details {
  display: grid;
  grid-template-columns: minmax(120px, 0.7fr) minmax(0, 1.3fr);
  gap: 16px;
  border-top: 1px solid var(--sisy-color-border-light);
  padding-top: 10px;
}

.live-detail {
  display: flex;
  flex-direction: column;
  gap: 5px;
  min-width: 0;
}

.live-detail strong {
  overflow: hidden;
  color: var(--sisy-color-text);
  font-size: 15px;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.live-detail-step strong {
  font-size: 13px;
}

.p-card-stats {
  display: flex;
  border-top: 1px solid var(--sisy-color-border-light);
  min-height: 68px;
  padding-top: 14px;
}

.p-stat {
  flex: 1;
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
}

.p-stat .l {
  font-size: 12px;
  color: var(--sisy-color-text-secondary);
}

.p-stat .v {
  font-size: 15px;
  font-weight: 600;
  color: var(--sisy-color-text);
}

.p-card-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  margin-top: auto;
}

.trigger-tag {
  display: inline-flex;
  align-items: center;
  height: 22px;
  padding: 0 10px;
  border-radius: var(--sisy-radius-pill);
  background: var(--sisy-color-bg);
  font-size: 11px;
  color: var(--sisy-color-text-secondary);
}

.plines-hint {
  margin-top: -4px;
}

/* G2（平板档降级次要列）：≤1024px 收起「触发方式」；≤880px 再收起
   「进度/成功率」，保留 状态/上次耗时/动作。桌面档不受影响。 */
@media (max-width: 1024px) {
  .toolbar-row {
    align-items: stretch;
  }

  .filter-chips,
  .toolbar-right {
    width: 100%;
  }

  .toolbar-right {
    justify-content: flex-start;
  }

  .project-filter {
    flex: 1 1 180px;
    width: auto;
    min-width: 180px;
  }

  .pc-trigger {
    display: none;
  }

  .pipe-thead,
  .pipe-row {
    column-gap: 18px;
    padding-inline: 20px;
  }
}

@media (max-width: 880px) {
  .pc-progress,
  .pc-rate {
    display: none;
  }
}
</style>
