<script setup lang="ts">
// 工作台（原型页一，spec #99，ADR-0019 数据面不变）：指标卡 + 最近构建表
// + 右栏（Agent 健康 / 收藏的流水线）。
//
// 数据源仍是概览快照端点 `GET /api/v1/overview`（单一来源，任意登录角色可
// 读）：指标卡（在途任务 = 槽位占用；构建 = 终态合计；队列深度；在线构建
// 机）+ 最近构建（含排队/运行中动态构建，契约票 #104）。
//
// 右栏「收藏的流水线」（W8 裁定，契约票 #104：用户级收藏端点契约先行 +
// mock）：条目 = 项目 / 流水线名 + 最近构建状态徽章 + 运行按钮 + 取消收藏；
// 无收藏时引导去流水线页（收藏入口随票 #105 落地）。运行成功后刷新概览
// 快照与收藏列表（W2：新构建即时可见，在途/队列计数真实变化）。
//
// - 快照失败 → loadError 报错（NAlert + 重试）；首载 NSkeleton 骨架屏。
// - 事项提示：构建机异常 + 最近一次构建失败的流水线，均可从置顶告警直达处置页。
// - 原型无对应数据的字段（分支/触发人）不造假：契约无分支字段，收藏条目
//   以「项目 / 流水线名」区分（fixture 的 main/release 名即分支口径）。

import { computed, onMounted, ref } from 'vue'
import { useRouter } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { NAlert, NButton, NIcon, NSkeleton, NText, useMessage } from 'naive-ui'
import { RefreshOutline, Star } from '@vicons/ionicons5'

import { useOverviewStore } from '@/stores/overview'
import { favoritesApi } from '@/api/client'
import { describeActionError } from '@/api/errors'
import type { PipelineFavoriteResponse } from '@/api/types'
import { formatDuration, relativeAge, relativeAgeKey } from '@/utils/format'
import { pipelineRowActionFor, runPipelineRowAction } from '@/utils/pipelineAction'

/** 最近构建行（overview store 已把 API 蛇形字段映射为驼峰）。 */
interface RecentBuildRow {
  project: string
  pipeline: string
  number: number
  status: string
  trigger: string
  triggerBy: string
  startedAt: number | null
  finishedAt: number | null
}

const { t } = useI18n()
const router = useRouter()
const message = useMessage()
const overview = useOverviewStore()

/** 工作台最近构建区只展示前 5 条，更多记录进入流水线页查看。 */
const RECENT_BUILDS_DISPLAY_LIMIT = 5

/** 队列原因 → 人读标签键（与后端 snapshot::classify 固定标签全集对应）。 */
function queueReasonKey(reason: string): string {
  return `overview.queueReason.${reason}`
}

// ===== 指标卡（原型 metric-card 形态：值 + 单位 + 副标） =====

const inflightPct = computed(() => {
  const s = overview.state
  if (!s || s.slotsTotal === 0) return 0
  return Math.round((s.slotsUsed / s.slotsTotal) * 100)
})

const buildsTotal = computed(() => {
  const s = overview.state
  if (!s) return 0
  return (
    s.buildsTodayTerminal.succeeded +
    s.buildsTodayTerminal.failed +
    s.buildsTodayTerminal.cancelled +
    s.buildsTodayTerminal.timeout
  )
})

/** 全部启用 Agent 在线（Agent 健康卡数值转绿）。 */
const agentsAllOnline = computed(() => {
  const s = overview.state
  return !!s && s.agentsTotal > 0 && s.agentsOnline === s.agentsTotal
})

/** 队列卡副标：有排队给首要原因，否则空闲（零阈值事实，ADR-0019）。 */
const queueSub = computed(() => {
  const s = overview.state
  if (!s) return ''
  if (s.queueDepth === 0) return t('overview.subIdle')
  const top = s.queueReasons[0]
  return top ? t('overview.queueTop', { reason: t(queueReasonKey(top.reason)) }) : t('overview.subIdle')
})

// ===== 最近构建表 =====

/** 构建状态 → 原型徽章类（蓝=运行/排队、绿=成功、红=失败、橙=超时、灰=取消）。 */
function statusBadgeClass(status: string): string {
  switch (status) {
    case 'running':
      return 'running'
    case 'queued':
      return 'info'
    case 'succeeded':
      return 'success'
    case 'failed':
      return 'failed'
    case 'timeout':
      return 'warning'
    default:
      return 'neutral'
  }
}

function buildStatusKey(status: string): string {
  return `buildStatus.${status}`
}

function triggerKey(trigger: string): string {
  return `triggerSource.${trigger}`
}

/** 构建耗时：终态 = finished-started；运行中 = now-started；未运行 = null。 */
function buildDuration(row: RecentBuildRow): number | null {
  if (row.startedAt == null) return null
  const end = row.finishedAt ?? Date.now()
  return Math.max(0, end - row.startedAt)
}

function relativeTimeText(ms: number | null): string {
  const age = relativeAge(ms)
  return t(relativeAgeKey(age), { n: age.n })
}

function openBuild(row: RecentBuildRow): void {
  void router.push({
    name: 'build-detail',
    params: { name: row.project, pipeline: row.pipeline, number: String(row.number) },
  })
}

// ===== Agent 健康卡（指标卡内嵌零阈值事实徽章：只亮异常，全正常收一枚） =====

interface HealthRow {
  key: string
  /** 卡内短标签（完整事实句入 title 提示）。 */
  short: string
  full: string
  issue: boolean
}

const healthRows = computed<HealthRow[]>(() => {
  const s = overview.state
  if (!s) return []
  return [
    {
      key: 'offline',
      short: t('overview.healthShortOffline'),
      full: t('overview.alertAgentsOffline'),
      issue: s.alerts.hasOfflineAgent,
    },
    {
      key: 'no-match',
      short: t('overview.healthShortNoMatch'),
      full: t('overview.alertNoMatch'),
      issue: s.alerts.hasNoMatch,
    },
    {
      key: 'draining',
      short: t('overview.healthShortDraining'),
      full: t('overview.alertDrainingIncompatible'),
      issue: s.alerts.hasDrainingIncompatible,
    },
  ]
})

/** 异常事实（健康卡只亮这些；无异常时显示「全部正常」一枚）。 */
const healthIssues = computed(() => healthRows.value.filter((r) => r.issue))

/**
 * 最近一次异常构建的流水线。
 *
 * 概览快照按最近活动倒序返回，因此同一流水线只保留首条，避免历史失败
 * 在最新构建已成功后仍继续占用事项提示。
 */
const failedPipelineIssues = computed<RecentBuildRow[]>(() => {
  const latestByPipeline = new Map<string, RecentBuildRow>()
  for (const row of overview.state?.recentBuilds ?? []) {
    const key = `${row.project}/${row.pipeline}`
    if (!latestByPipeline.has(key)) latestByPipeline.set(key, row)
  }
  return [...latestByPipeline.values()].filter((row) => row.status === 'failed' || row.status === 'timeout')
})

function pipelineAttentionPrefix(status: string): string {
  return status === 'timeout'
    ? t('overview.timeoutPipelinePrefix')
    : t('overview.failedPipelinePrefix')
}

/** 队列压力是处置台中的独立事项，使用快照事实而不是人为阈值。 */
const queuePressure = computed(() => overview.state?.queueDepth ?? 0)

/** 首屏摘要只回答一个问题：当前是否需要介入。 */
const systemNeedsAttention = computed(
  () => healthIssues.value.length > 0 || failedPipelineIssues.value.length > 0 || queuePressure.value > 0,
)

const attentionCount = computed(
  () => healthIssues.value.length + failedPipelineIssues.value.length + (queuePressure.value > 0 ? 1 : 0),
)

const recentBuilds = computed(() =>
  (overview.state?.recentBuilds ?? []).slice(0, RECENT_BUILDS_DISPLAY_LIMIT),
)

function buildDetailRoute(row: RecentBuildRow) {
  return {
    name: 'build-detail' as const,
    params: { name: row.project, pipeline: row.pipeline, number: String(row.number) },
  }
}

// ===== 右栏：收藏的流水线（W8 裁定；契约票 #104 收藏端点） =====

const favorites = ref<PipelineFavoriteResponse[]>([])
const favoritesLoading = ref(false)
const favoritesError = ref('')

async function loadFavorites(): Promise<void> {
  favoritesError.value = ''
  favoritesLoading.value = true
  try {
    favorites.value = await favoritesApi.list()
  } catch (err) {
    favoritesError.value = err instanceof Error ? err.message : String(err)
  } finally {
    favoritesLoading.value = false
  }
}

function openPipelineBuilds(project: string, pipeline: string): void {
  void router.push({
    name: 'build-list',
    params: { name: project, pipeline },
  })
}

/** 直触手动触发（缺省参数；runner 档之外 403 就地 toast）。 */
const triggering = ref(false)

function favoriteAction(favorite: PipelineFavoriteResponse) {
  return pipelineRowActionFor(favorite.latest_build?.status)
}

function favoriteLatestTimeText(favorite: PipelineFavoriteResponse): string {
  const build = favorite.latest_build
  return relativeTimeText(build?.finished_at ?? build?.started_at ?? null)
}

/** 收藏卡片上的运行/终止/失败重试动作，与流水线页保持同一语义。 */
async function runFavoritePipeline(favorite: PipelineFavoriteResponse): Promise<void> {
  if (triggering.value) return
  triggering.value = true
  try {
    const action = favoriteAction(favorite)
    const accepted = await runPipelineRowAction(action.kind, {
      project: favorite.project,
      pipeline: favorite.pipeline,
      latest: favorite.latest_build,
    })
    message.success(
      accepted.key === 'plines.triggered' ? t(accepted.key, accepted.params) : t(accepted.key),
    )
    void overview.load()
    void loadFavorites()
  } catch (err) {
    message.error(describeActionError(err))
  } finally {
    triggering.value = false
  }
}

/** 取消收藏（行内操作：仅被点行禁用，成功后重载清单 + toast 可感知）。 */
const unfavoriting = ref<string | null>(null)

async function unfavorite(project: string, pipeline: string): Promise<void> {
  const key = `${project}/${pipeline}`
  if (unfavoriting.value != null) return
  unfavoriting.value = key
  try {
    await favoritesApi.remove(project, pipeline)
    message.success(t('overview.unfavorited'))
    await loadFavorites()
  } catch (err) {
    message.error(describeActionError(err))
  } finally {
    unfavoriting.value = null
  }
}

onMounted(() => {
  void overview.load()
  void loadFavorites()
})
</script>

<template>
  <div class="workbench-page">
    <!-- 快照失败：整页报错 + 重试（NAlert type=error）。 -->
    <n-alert
      v-if="overview.loadError"
      type="error"
      :title="overview.loadError"
      role="alert"
      class="workbench-error"
      data-testid="overview-error"
    >
      <n-button size="small" @click="overview.load()">
        <template #icon>
          <n-icon :component="RefreshOutline" />
        </template>
        {{ t('overview.retry') }}
      </n-button>
    </n-alert>

    <!-- 首载骨架屏（数据到达后替换）。 -->
    <div v-if="overview.loading && overview.state == null" class="workbench-skeleton" data-testid="overview-skeleton">
      <div class="metric-row">
        <n-skeleton v-for="i in 4" :key="i" text :repeat="3" height="40px" class="workbench-skeleton-card" />
      </div>
      <n-skeleton text :repeat="4" height="32px" class="workbench-skeleton-table" />
    </div>

    <template v-if="overview.state != null">
      <div class="overview-grid" data-testid="overview-grid">
        <main class="status-column">
          <!-- 指标卡行（原型 metrics-row）。 -->
          <section class="metric-row" aria-label="metrics">
        <div class="metric-card">
          <span class="metric-label">{{ t('overview.metricBuilds') }}</span>
          <span class="metric-value">
            {{ buildsTotal }}<span class="unit">{{ t('overview.unitTimes') }}</span>
          </span>
          <span class="metric-sub green">
            {{ t('overview.subSuccessFail', { ok: overview.state.buildsTodayTerminal.succeeded, ng: overview.state.buildsTodayTerminal.failed }) }}
          </span>
        </div>
        <div class="metric-card">
          <span class="metric-label">{{ t('overview.metricInflight') }}</span>
          <span class="metric-value">
            {{ overview.state.slotsUsed }}<span class="unit">/ {{ overview.state.slotsTotal }}</span>
          </span>
          <span class="metric-sub">{{ t('overview.subUsageRate', { pct: inflightPct }) }}</span>
        </div>
        <div class="metric-card">
          <span class="metric-label">{{ t('overview.metricQueue') }}</span>
          <span class="metric-value">
            {{ overview.state.queueDepth }}<span class="unit">{{ t('overview.unitTasks') }}</span>
          </span>
          <span class="metric-sub">{{ queueSub }}</span>
        </div>
        <!-- Agent 健康卡（与系统指标同行）：在线比 + 三类零阈值事实徽章。 -->
        <div class="metric-card health-card">
          <span class="metric-label">{{ t('overview.agentHealth') }}</span>
          <span class="metric-value" :class="{ green: agentsAllOnline }">
            {{ overview.state.agentsOnline }}<span class="unit">/ {{ overview.state.agentsTotal }}{{ t('overview.unitAgents') }}</span>
          </span>
          <span v-if="overview.state.agentsTotal === 0" class="metric-sub">
            {{ t('overview.noAgentsRow') }}
          </span>
          <span v-else class="health-badges">
            <span
              v-for="row in healthIssues"
              :key="row.key"
              class="badge failed"
              :title="row.full"
            >
              {{ row.short }}
            </span>
            <span v-if="healthIssues.length === 0" class="badge success">
              {{ t('overview.healthAllOk') }}
            </span>
          </span>
        </div>
          </section>

          <section class="attention-panel" aria-labelledby="attention-panel-title">
            <div class="attention-panel-header">
              <div>
                <h2 id="attention-panel-title" class="card-title">{{ t('overview.attentionTitle') }}</h2>
              </div>
              <span v-if="systemNeedsAttention" class="attention-count">{{ t('overview.attentionCount', { n: attentionCount }) }}</span>
              <span v-else class="attention-count attention-count--quiet">{{ t('overview.attentionNone') }}</span>
            </div>

            <!-- 构建机事项与流水线事项分开呈现，分别提供对应的处理入口。 -->
            <section v-if="healthIssues.length > 0" class="workbench-attention" aria-label="agent alerts">
              <n-alert type="warning" :title="t('overview.agentAttentionTitle')" :show-icon="true">
                <ul class="attention-list">
                  <li v-for="issue in healthIssues" :key="issue.key">{{ issue.full }}</li>
                </ul>
                <router-link class="attention-link" :to="{ name: 'machines' }">
                  {{ t('overview.reviewAgents') }}
                </router-link>
              </n-alert>
            </section>

            <section v-if="queuePressure > 0" class="workbench-attention" aria-label="queue alerts">
              <n-alert type="warning" :title="t('overview.queueAttentionTitle')" :show-icon="true">
                <p class="attention-summary">{{ t('overview.queueAttention', { n: queuePressure }) }}</p>
                <router-link class="attention-link" :to="{ name: 'pipelines' }">
                  {{ t('overview.reviewQueue') }}
                </router-link>
              </n-alert>
            </section>

            <section v-if="failedPipelineIssues.length > 0" class="workbench-attention" aria-label="pipeline alerts">
              <n-alert type="warning" :title="t('overview.pipelineAttentionTitle')" :show-icon="true">
                <ul class="attention-list">
                  <li v-for="build in failedPipelineIssues" :key="`${build.project}-${build.pipeline}-${build.number}`">
                    <span>{{ pipelineAttentionPrefix(build.status) }}</span>
                    <router-link class="attention-build-link" :to="buildDetailRoute(build)">
                      {{ build.project }} / {{ build.pipeline }} #{{ build.number }}
                    </router-link>
                  </li>
                </ul>
              </n-alert>
            </section>
          </section>
        </main>

        <aside class="sisy-card system-health-panel" aria-label="system health">
          <div class="card-header">
            <div>
              <h2 class="card-title">{{ t('overview.systemHealth') }}</h2>
            </div>
            <span class="health-summary" :class="{ 'health-summary--attention': systemNeedsAttention }">
              {{ systemNeedsAttention ? t('overview.healthIssue') : t('overview.healthOk') }}
            </span>
          </div>
          <div class="health-facts">
            <div class="health-fact">
              <span>{{ t('overview.healthOnline') }}</span>
              <strong>{{ overview.state.agentsOnline }} / {{ overview.state.agentsTotal }}</strong>
            </div>
            <div class="health-fact">
              <span>{{ t('overview.healthQueue') }}</span>
              <strong :class="{ 'health-value--attention': queuePressure > 0 }">{{ queuePressure }}</strong>
            </div>
            <div class="health-fact">
              <span>{{ t('overview.healthSlots') }}</span>
              <strong>{{ overview.state.slotsUsed }} / {{ overview.state.slotsTotal }}</strong>
            </div>
          </div>
          <div class="health-fact-list">
            <div v-for="row in healthRows" :key="row.key" class="health-fact-row">
              <span class="health-dot" :class="{ 'health-dot--issue': row.issue }" aria-hidden="true"></span>
              <span>{{ row.short }}</span>
              <span class="health-fact-state">{{ row.issue ? t('overview.healthIssue') : t('overview.healthOk') }}</span>
            </div>
          </div>
          <router-link class="panel-link" :to="{ name: 'machines' }">{{ t('overview.reviewAgents') }}</router-link>
        </aside>
      </div>

      <div class="dash-main" data-testid="overview-lower-grid">
        <!-- 最近构建（原型 runs-card）。 -->
        <section class="sisy-card runs-card" aria-label="recent builds">
          <div class="card-header">
            <h2 class="card-title">{{ t('overview.recentRuns') }}</h2>
            <router-link class="card-link" :to="{ name: 'pipelines' }">
              {{ t('overview.viewPipelines') }}
            </router-link>
          </div>
          <div class="runs-head">
            <span class="col-name">{{ t('overview.colName') }}</span>
            <span class="col-build-number">{{ t('overview.colBuildNumber') }}</span>
            <span class="col-status">{{ t('overview.colStatus') }}</span>
            <span class="col-trigger">{{ t('overview.colTrigger') }}</span>
            <span class="col-trigger-by">{{ t('overview.colTriggerBy') }}</span>
            <span class="col-duration">{{ t('overview.colDuration') }}</span>
            <span class="col-time">{{ t('overview.colTime') }}</span>
          </div>
          <div v-if="recentBuilds.length > 0" class="runs-body">
            <button
              v-for="row in recentBuilds"
              :key="`${row.project}-${row.pipeline}-${row.number}`"
              type="button"
              class="run-row"
              @click="openBuild(row)"
            >
              <span class="col-name">
                <span class="run-name">
                  <span class="run-project">{{ row.project }}</span>
                  <span class="run-separator">/</span>
                  <span class="run-pipeline">{{ row.pipeline }}</span>
                </span>
              </span>
              <span class="col-build-number">#{{ row.number }}</span>
              <span class="col-status">
                <span class="badge" :class="statusBadgeClass(row.status)">{{ t(buildStatusKey(row.status)) }}</span>
              </span>
              <span class="col-trigger">{{ t(triggerKey(row.trigger)) }}</span>
              <span class="col-trigger-by">{{ row.triggerBy || '—' }}</span>
              <span class="col-duration">{{ formatDuration(buildDuration(row)) }}</span>
              <span class="col-time">{{ relativeTimeText(row.finishedAt ?? row.startedAt) }}</span>
            </button>
          </div>
          <div v-else class="runs-empty">
            <n-text depth="3">{{ t('overview.recentBuildsEmpty') }}</n-text>
          </div>
        </section>

        <!-- 右栏：收藏的流水线（W8 裁定；无收藏引导去流水线页）。 -->
        <aside class="dash-right">
          <section class="sisy-card" aria-label="favorite pipelines">
            <div class="card-header">
              <h2 class="card-title">{{ t('overview.favPipelines') }}</h2>
            </div>
            <!-- 收藏清单加载失败：卡内报错 + 重试（不拖垮整页）。 -->
            <div v-if="favoritesError" class="runs-empty">
              <n-text type="error" data-testid="fav-error">{{ favoritesError }}</n-text>
              <n-button size="small" class="fav-retry" @click="loadFavorites">
                <template #icon>
                  <n-icon :component="RefreshOutline" />
                </template>
                {{ t('overview.retry') }}
              </n-button>
            </div>
            <template v-else-if="favoritesLoading">
              <div class="fav-list">
                <n-skeleton v-for="i in 2" :key="i" text height="40px" class="fav-skeleton" />
              </div>
            </template>
            <div v-else-if="favorites.length > 0" class="fav-list">
              <article
                v-for="p in favorites"
                :key="`${p.project}-${p.pipeline}`"
                class="fav-row"
              >
                <button type="button" class="fav-name" @click="openPipelineBuilds(p.project, p.pipeline)">
                  <span class="fav-title">
                    <span class="fav-project">{{ p.project }}</span>
                    <span class="fav-separator" aria-hidden="true">/</span>
                    <span class="fav-pipeline">{{ p.pipeline }}</span>
                  </span>
                  <span v-if="p.latest_build" class="fav-meta">
                    <span class="fav-build-number">{{ t('overview.latestBuild', { n: p.latest_build.number }) }}</span>
                    <span class="badge" :class="statusBadgeClass(p.latest_build.status)">
                      {{ t(buildStatusKey(p.latest_build.status)) }}
                    </span>
                    <span class="fav-time">{{ favoriteLatestTimeText(p) }}</span>
                  </span>
                  <span v-else class="fav-meta">
                    <span class="badge neutral">{{ t('plines.noRun') }}</span>
                  </span>
                </button>
                <div class="fav-actions">
                  <button
                    type="button"
                    class="btn-outline fav-action"
                    :class="favoriteAction(p).cls"
                    :disabled="triggering"
                    @click="runFavoritePipeline(p)"
                  >
                    {{ t(favoriteAction(p).labelKey) }}
                  </button>
                  <button
                    type="button"
                    class="fav-remove"
                    :title="t('overview.unfavorite')"
                    :aria-label="t('overview.unfavorite')"
                    :disabled="unfavoriting === `${p.project}/${p.pipeline}`"
                    @click="unfavorite(p.project, p.pipeline)"
                  >
                    <n-icon :component="Star" />
                  </button>
                </div>
              </article>
            </div>
            <div v-else class="runs-empty fav-empty">
              <n-text depth="3">{{ t('overview.favEmpty') }}</n-text>
              <n-text depth="3" class="fav-empty-hint">{{ t('overview.favEmptyHint') }}</n-text>
              <router-link class="fav-empty-link" :to="{ name: 'pipelines' }">
                {{ t('overview.goPipelines') }}
              </router-link>
            </div>
          </section>
        </aside>
      </div>
    </template>
  </div>
</template>

<style scoped>
.workbench-page {
  display: flex;
  flex-direction: column;
  gap: 20px;
}

/* 首屏：左侧回答系统是否需要介入，右侧保留可扫描的健康事实。 */
.overview-grid {
  display: grid;
  grid-template-columns: minmax(0, 1.55fr) minmax(280px, 0.75fr);
  gap: 20px;
  align-items: start;
}

.status-column {
  display: flex;
  min-width: 0;
  flex-direction: column;
  gap: 16px;
}

.attention-panel {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding: 20px;
  border: 1px solid var(--sisy-color-border);
  border-radius: var(--sisy-radius-card);
  background: var(--sisy-color-surface);
}

.attention-panel-header,
.attention-panel-header > div {
  display: flex;
  align-items: center;
}

.attention-panel-header > div {
  align-items: flex-start;
  flex-direction: column;
}

.attention-panel-header {
  justify-content: space-between;
  gap: 12px;
}

.attention-count,
.health-summary {
  color: var(--sisy-color-warning);
  font-size: 12px;
  font-weight: 700;
}

.attention-count--quiet,
.health-summary:not(.health-summary--attention) {
  color: var(--sisy-color-success);
}

.attention-summary {
  margin: 0;
}

.system-health-panel {
  align-self: stretch;
  min-width: 0;
  padding: 20px;
}

.system-health-panel .card-header {
  padding: 0;
}

.health-facts {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 8px;
  margin-top: 18px;
}

.health-fact {
  display: flex;
  min-width: 0;
  flex-direction: column;
  gap: 5px;
  padding: 10px;
  border-radius: var(--sisy-radius-small);
  background: var(--sisy-color-bg);
}

.health-fact span {
  color: var(--sisy-color-text-tertiary);
  font-size: 10px;
}

.health-fact strong {
  color: var(--sisy-color-text);
  font-size: 15px;
}

.health-value--attention {
  color: var(--sisy-color-warning) !important;
}

.health-fact-list {
  display: flex;
  flex-direction: column;
  gap: 10px;
  margin: 20px 0;
}

.health-fact-row {
  display: grid;
  grid-template-columns: 8px minmax(0, 1fr) auto;
  align-items: center;
  gap: 9px;
  color: var(--sisy-color-text-secondary);
  font-size: 12px;
}

.health-dot {
  width: 8px;
  height: 8px;
  border-radius: 50%;
  background: var(--sisy-color-success);
}

.health-dot--issue {
  background: var(--sisy-color-danger);
}

.health-fact-state {
  color: var(--sisy-color-text-tertiary);
  font-size: 11px;
}

.panel-link {
  margin-top: auto;
  color: var(--sisy-color-primary);
  font-size: 12px;
  font-weight: 600;
  text-decoration: none;
}

.panel-link:hover {
  text-decoration: underline;
}

.workbench-error {
  margin-bottom: 4px;
}

.workbench-attention {
  margin-bottom: 0;
}

.attention-list {
  margin: 0;
  padding-left: 20px;
}

.attention-link {
  display: inline-flex;
  margin-top: 10px;
  color: var(--sisy-color-primary);
  font-size: 13px;
  font-weight: 600;
  text-decoration: none;
}

.attention-link:hover {
  text-decoration: underline;
}

.attention-build-link {
  margin: 0 4px;
  color: var(--sisy-color-primary);
  font-weight: 600;
  text-decoration: underline;
  text-underline-offset: 2px;
  transition: color 0.15s;
}

.attention-build-link:hover {
  color: var(--sisy-color-primary-hover);
}

.attention-build-link:focus-visible {
  outline: 2px solid var(--sisy-color-primary);
  outline-offset: 2px;
}

.workbench-skeleton {
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.workbench-skeleton-card {
  width: 100%;
}

/* 底部：最近构建与收藏流水线并排，窄屏再收为单列。 */
.dash-main {
  display: grid;
  grid-template-columns: minmax(0, 1.55fr) minmax(280px, 0.75fr);
  gap: 20px;
  align-items: start;
}

.runs-card {
  width: 100%;
  min-width: 0;
}

/* 表头（原型 table-head）。 */
.runs-head {
  display: flex;
  align-items: center;
  padding: 0 20px;
  height: 40px;
  border-top: 1px solid var(--sisy-color-border);
  border-bottom: 1px solid var(--sisy-color-border);
}

.runs-head span {
  font-size: 12px;
  font-weight: 500;
  color: var(--sisy-color-text-secondary);
}

.runs-body {
  display: flex;
  flex-direction: column;
}

.run-row {
  display: flex;
  align-items: center;
  padding: 0 20px;
  min-height: 64px;
  border: none;
  border-bottom: 1px solid var(--sisy-color-border-light);
  background: none;
  font-family: inherit;
  text-align: left;
  cursor: pointer;
  transition: background 0.15s, box-shadow 0.15s;
  width: 100%;
}

.run-row:last-child {
  border-bottom: none;
}

.run-row:hover,
.run-row:focus-within {
  position: relative;
  z-index: 1;
  background: var(--sisy-color-surface);
  box-shadow: inset 0 0 0 1px var(--sisy-color-primary), 0 4px 16px rgba(0, 0, 0, 0.06);
}

.col-name {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.run-name {
  display: flex;
  align-items: baseline;
  gap: 6px;
  min-width: 0;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}

.run-project {
  min-width: 0;
  overflow: hidden;
  color: var(--sisy-color-text-secondary);
  font-size: 13px;
  font-weight: 500;
  text-overflow: ellipsis;
}

.run-separator {
  flex-shrink: 0;
  color: var(--sisy-color-text-tertiary);
  font-size: 13px;
  font-weight: 400;
}

.run-pipeline {
  min-width: 0;
  overflow: hidden;
  color: var(--sisy-color-text);
  font-size: 15px;
  font-weight: 700;
  text-overflow: ellipsis;
}

.col-build-number {
  width: 64px;
  flex-shrink: 0;
  font-size: 13px;
  color: var(--sisy-color-text-secondary);
}

.col-status {
  width: 84px;
  display: flex;
}

.col-trigger {
  width: 80px;
  font-size: 13px;
  color: var(--sisy-color-text);
}

.col-trigger-by {
  width: 80px;
  overflow: hidden;
  color: var(--sisy-color-text);
  font-size: 13px;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.col-duration {
  width: 80px;
  font-size: 13px;
  color: var(--sisy-color-text);
}

.col-time {
  width: 96px;
  font-size: 12px;
  color: var(--sisy-color-text-secondary);
}

.runs-empty {
  padding: 24px 20px;
}

/* 收藏流水线卡片列表。 */
.dash-right {
  width: 100%;
  display: flex;
  flex-direction: column;
  gap: 20px;
}

/* Agent 健康卡：事实徽章行（紧凑胶囊，完整句入 title）。 */
.health-badges {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.fav-list {
  padding: 0 0 8px;
}

.fav-row {
  display: flex;
  align-items: center;
  gap: 12px;
  min-height: 68px;
  padding: 10px 20px;
  border-bottom: 1px solid var(--sisy-color-border-light);
  transition: background 0.15s, box-shadow 0.15s;
}

.fav-row:last-child {
  border-bottom: none;
}

.fav-row:hover,
.fav-row:focus-within {
  position: relative;
  z-index: 1;
  background: var(--sisy-color-surface);
  box-shadow: inset 0 0 0 1px var(--sisy-color-primary), 0 4px 16px rgba(0, 0, 0, 0.06);
}

.fav-name {
  flex: 1;
  min-width: 0;
  border: none;
  background: none;
  padding: 0;
  cursor: pointer;
  text-align: left;
  font-family: inherit;
  color: var(--sisy-color-text);
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.fav-name:hover {
  color: var(--sisy-color-primary);
}

/* 标题行：项目 / 流水线，项目作为上下文、流水线作为视觉主体。 */
.fav-title {
  display: flex;
  align-items: baseline;
  gap: 7px;
  min-width: 0;
}

.fav-project {
  min-width: 0;
  overflow: hidden;
  color: var(--sisy-color-text-secondary);
  font-size: 12px;
  font-weight: 500;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.fav-separator {
  color: var(--sisy-color-text-secondary);
  font-size: 14px;
}

.fav-pipeline {
  min-width: 0;
  overflow: hidden;
  color: var(--sisy-color-text);
  font-size: 13px;
  font-weight: 600;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.fav-meta {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 7px;
  color: var(--sisy-color-text-secondary);
  font-size: 11px;
}

.fav-build-number {
  font-weight: 600;
  color: var(--sisy-color-text-secondary);
}

.fav-time {
  color: var(--sisy-color-text-tertiary);
}

.fav-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}

.fav-action {
  min-width: 56px;
}

/* 取消收藏（行内图标按钮；默认弱化，hover 点亮）。 */
.fav-remove {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 28px;
  height: 28px;
  border: none;
  border-radius: var(--sisy-radius-small);
  background: none;
  color: var(--sisy-color-warning);
  cursor: pointer;
  flex-shrink: 0;
  transition: background 0.15s;
}

.fav-remove:hover {
  background: var(--sisy-color-bg);
}

.fav-remove:disabled {
  opacity: 0.5;
  cursor: default;
}

.fav-retry {
  margin-top: 8px;
}

/* 空态：引导去流水线页收藏（W8 定稿：不回退展示最近流水线）。 */
.fav-empty {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 6px;
}

.fav-empty-hint {
  font-size: 12px;
}

.fav-empty-link {
  font-size: 13px;
  color: var(--sisy-color-primary);
  text-decoration: none;
}

.fav-empty-link:hover {
  text-decoration: underline;
}

.fav-skeleton {
  width: 100%;
  margin-bottom: 8px;
}

@media (max-width: 560px) {
  .fav-row {
    align-items: flex-start;
    flex-direction: column;
  }

  .fav-name {
    width: 100%;
  }

  .fav-actions {
    width: 100%;
    justify-content: flex-end;
  }
}

/* 平板档（~768px，侧栏未折叠）：最近构建表降级次要列——时间列最先收起，
   触发列随之（G2：列挤压不可读；桌面档不受影响）。 */
@media (max-width: 900px) {
  .overview-grid,
  .dash-main {
    grid-template-columns: minmax(0, 1fr);
  }

  .system-health-panel {
    align-self: auto;
  }

  .runs-head .col-time,
  .run-row .col-time {
    display: none;
  }

  .runs-head .col-trigger-by,
  .run-row .col-trigger-by {
    display: none;
  }
}

@media (max-width: 560px) {
  .health-facts {
    grid-template-columns: 1fr;
  }
}

@media (max-width: 780px) {
  .runs-head .col-trigger,
  .run-row .col-trigger {
    display: none;
  }
}
</style>
