<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRouter } from 'vue-router'
import { NAlert, NEmpty, NSkeleton } from 'naive-ui'

import { buildsApi, pipelinesApi } from '@/api/client'
import { describeSubmitError } from '@/api/errors'
import type { BuildSummaryResponse, PipelineStatsResponse, ProjectDetailResponse } from '@/api/types'
import { formatDuration, relativeAge, relativeAgeKey, statusBadgeClass } from '@/utils/format'

const props = defineProps<{ project: ProjectDetailResponse; refreshToken?: number }>()
const { t } = useI18n()
const router = useRouter()

interface PipelineRow {
  name: string
  stats: PipelineStatsResponse | null
}

const rows = ref<PipelineRow[]>([])
const pipelinesLoading = ref(true)
const pipelinesError = ref('')
const statsError = ref('')
const recent = ref<BuildSummaryResponse[]>([])
const buildsLoading = ref(true)
const buildsError = ref('')
const lastUpdated = ref<number | null>(null)
let timer: ReturnType<typeof setInterval> | null = null

const attentionRows = computed(() => rows.value.filter((row) => {
  const status = row.stats?.latest_build?.status
  return status === 'failed' || status === 'timeout'
}))
const runningCount = computed(() => rows.value.filter((row) => row.stats?.latest_build?.status === 'running').length)
const queuedCount = computed(() => rows.value.filter((row) => row.stats?.latest_build?.status === 'queued').length)
const attentionCount = computed(() => attentionRows.value.length)
const pipelineCount = computed(() => props.project.pipeline_count || rows.value.length)
const statsComplete = computed(() => rows.value.every((row) => row.stats != null))
const emptyProjectData = computed(() => !pipelinesLoading.value && !buildsLoading.value && !pipelinesError.value && !buildsError.value && rows.value.length === 0 && recent.value.length === 0)
const hasLive = computed(() => rows.value.some((row) => ['queued', 'running'].includes(row.stats?.latest_build?.status ?? '')) || recent.value.some((row) => ['queued', 'running'].includes(row.status)))

function statusLabel(status: string | undefined): string {
  return status ? t(`buildStatus.${status}`) : t('workspace.notRun')
}

function relativeTime(ms: number | null | undefined): string {
  const age = relativeAge(ms ?? null)
  return t(relativeAgeKey(age), { n: age.n })
}

function openPipelines(query: Record<string, string> = {}): void {
  void router.push({ name: 'project-pipelines', params: { name: props.project.name }, query })
}

function openPipeline(pipeline: string): void {
  void router.push({ name: 'build-list', params: { name: props.project.name, pipeline } })
}

function openBuild(row: BuildSummaryResponse): void {
  void router.push({ name: 'build-detail', params: { name: props.project.name, pipeline: row.pipeline_name, number: String(row.number) } })
}

async function loadPipelines(): Promise<void> {
  pipelinesLoading.value = true
  pipelinesError.value = ''
  statsError.value = ''
  try {
    const list = await pipelinesApi.list()
    const mine = list.items.filter((item) => item.project === props.project.name)
    const previous = new Map(rows.value.map((row) => [row.name, row.stats]))
    const results = await Promise.all(mine.map(async (item): Promise<PipelineRow> => {
      try {
        return { name: item.pipeline, stats: await pipelinesApi.stats(props.project.name, item.pipeline, 20) }
      } catch (err) {
        statsError.value = describeSubmitError(err)
        return { name: item.pipeline, stats: previous.get(item.pipeline) ?? null }
      }
    }))
    rows.value = results
    lastUpdated.value = Date.now()
  } catch (err) {
    pipelinesError.value = describeSubmitError(err)
  } finally {
    pipelinesLoading.value = false
  }
}

async function loadBuilds(): Promise<void> {
  buildsLoading.value = true
  buildsError.value = ''
  try {
    recent.value = (await buildsApi.listProject(props.project.name, { page: 1, limit: 5 })).items
    lastUpdated.value = Date.now()
  } catch (err) {
    buildsError.value = describeSubmitError(err)
  } finally {
    buildsLoading.value = false
  }
}

async function refresh(): Promise<void> {
  await Promise.all([loadPipelines(), loadBuilds()])
}

async function refreshLive(): Promise<void> {
  if (document.visibilityState === 'visible' && hasLive.value) await refresh()
}

onMounted(() => {
  void refresh()
  timer = setInterval(() => void refreshLive(), 5000)
})
watch(() => props.refreshToken, () => { if (props.refreshToken != null) void refresh() })
onBeforeUnmount(() => { if (timer != null) clearInterval(timer) })
</script>

<template>
  <div class="workspace-overview" data-testid="project-overview">
    <section class="workspace-summary" :aria-label="t('workspace.summary')" data-testid="project-summary">
      <button type="button" class="summary-card" data-testid="summary-running" @click="openPipelines({ status: 'running' })">
        <span class="summary-label">{{ t('workspace.running') }}</span><strong>{{ statsComplete ? runningCount : '—' }}</strong>
      </button>
      <button type="button" class="summary-card" data-testid="summary-queued" @click="openPipelines({ status: 'queued' })">
        <span class="summary-label">{{ t('workspace.queued') }}</span><strong>{{ statsComplete ? queuedCount : '—' }}</strong>
      </button>
      <button type="button" class="summary-card" data-testid="summary-attention" @click="openPipelines({ status: 'attention' })">
        <span class="summary-label">{{ t('workspace.attention') }}</span><strong>{{ statsComplete ? attentionCount : '—' }}</strong>
      </button>
      <button type="button" class="summary-card" data-testid="summary-pipelines" @click="openPipelines()">
        <span class="summary-label">{{ t('workspace.pipelines') }}</span><strong>{{ pipelineCount }}</strong>
      </button>
    </section>

    <n-alert v-if="pipelinesError" type="error" role="alert" data-testid="overview-pipelines-error" :title="pipelinesError">
      <button type="button" class="btn-outline" @click="loadPipelines">{{ t('common.retry') }}</button>
    </n-alert>
    <section v-if="emptyProjectData" class="workspace-card combined-empty" data-testid="overview-empty-project">
      <n-empty :description="t('workspace.noPipelinesYet')" />
    </section>
    <section v-if="!emptyProjectData" class="workspace-card attention-card" :aria-label="t('workspace.attentionTitle')">
      <div class="workspace-card-header"><h3>{{ t('workspace.attentionTitle') }}</h3><span v-if="statsError" class="stale-note" role="status">{{ t('workspace.partialUpdate') }} · {{ statsError }}</span></div>
      <div v-if="pipelinesLoading && rows.length === 0" class="card-skeleton"><n-skeleton text :repeat="3" height="36px" /></div>
      <n-empty v-else-if="rows.length === 0 && !pipelinesError" :description="t('workspace.noPipelinesYet')" data-testid="overview-no-pipelines" />
      <n-empty v-else-if="statsError && !statsComplete" :description="t('workspace.partialUpdate')" data-testid="overview-stats-partial" />
      <n-empty v-else-if="attentionRows.length === 0" :description="t('workspace.noAttention')" data-testid="overview-no-attention" />
      <div v-else class="attention-list">
        <button v-for="row in attentionRows" :key="row.name" type="button" class="attention-row" :data-testid="`attention-${row.name}`" @click="openPipeline(row.name)">
          <span><strong>{{ row.name }}</strong><small>{{ statusLabel(row.stats?.latest_build?.status) }}</small></span>
          <span class="badge" :class="statusBadgeClass(row.stats?.latest_build?.status ?? '')">{{ statusLabel(row.stats?.latest_build?.status) }}</span>
        </button>
      </div>
    </section>

    <section v-if="!emptyProjectData" class="workspace-card" :aria-label="t('workspace.recentBuilds')">
      <div class="workspace-card-header"><h3>{{ t('workspace.recentBuilds') }}</h3><router-link class="card-link" :to="{ name: 'project-builds', params: { name: project.name } }">{{ t('workspace.viewAllBuilds') }}</router-link></div>
      <n-alert v-if="buildsError" type="error" role="alert" data-testid="overview-builds-error" :title="buildsError"><button type="button" class="btn-outline" @click="loadBuilds">{{ t('common.retry') }}</button>
      </n-alert>
      <div v-if="buildsLoading && recent.length === 0" class="card-skeleton"><n-skeleton text :repeat="5" height="36px" /></div>
      <n-empty v-else-if="recent.length === 0 && !buildsError" :description="t('workspace.noBuildsYet')" data-testid="overview-no-builds" />
      <div v-else-if="recent.length > 0" class="recent-list">
        <button v-for="row in recent" :key="`${row.pipeline_name}-${row.number}-${row.attempt}`" type="button" class="recent-row" :data-testid="`recent-build-${row.pipeline_name}-${row.number}`" @click="openBuild(row)">
          <span class="recent-main"><strong>{{ row.pipeline_name }} #{{ row.number }}</strong><small>{{ row.trigger_by || '—' }}</small></span>
          <span class="badge" :class="statusBadgeClass(row.status)">{{ statusLabel(row.status) }}</span>
          <span class="recent-meta">{{ formatDuration(row.started_at == null ? null : (row.finished_at ?? Date.now()) - row.started_at) }}</span>
          <span class="recent-meta">{{ relativeTime(row.updated_at) }}</span>
        </button>
      </div>
      <p v-if="lastUpdated" class="updated-note" role="status">{{ t('workspace.updatedAt', { time: relativeTime(lastUpdated) }) }}</p>
    </section>
  </div>
</template>

<style scoped>
.workspace-overview { display: grid; gap: 16px; }
.workspace-summary { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 12px; }
.summary-card { display: flex; flex-direction: column; align-items: flex-start; gap: 7px; padding: 16px; border: 1px solid var(--sisy-color-border); border-radius: 10px; background: var(--sisy-color-card); color: var(--sisy-color-text); text-align: left; cursor: pointer; }
.summary-card:hover { border-color: var(--sisy-color-primary); }
.summary-label { color: var(--sisy-color-text-2); font-size: 13px; }
.summary-card strong { font-size: 28px; }
.workspace-card { border: 1px solid var(--sisy-color-border); border-radius: 10px; background: var(--sisy-color-card); padding: 18px; }
.workspace-card-header { display: flex; align-items: center; justify-content: space-between; gap: 12px; margin-bottom: 12px; }
.workspace-card h3 { margin: 0; font-size: 16px; }
.attention-list, .recent-list { display: grid; }
.attention-row, .recent-row { width: 100%; display: grid; align-items: center; gap: 12px; padding: 11px 4px; border: 0; border-bottom: 1px solid var(--sisy-color-border); background: none; color: inherit; text-align: left; cursor: pointer; }
.attention-row { grid-template-columns: 1fr auto; }
.recent-row { grid-template-columns: minmax(180px, 1fr) auto 110px 100px; }
.attention-row:last-child, .recent-row:last-child { border-bottom: 0; }
.attention-row:hover, .recent-row:hover { background: var(--sisy-color-hover); }
.attention-row span:first-child, .recent-main { display: flex; flex-direction: column; gap: 3px; }
small, .recent-meta, .stale-note, .updated-note { color: var(--sisy-color-text-3); font-size: 12px; }
.updated-note { margin: 12px 0 0; }
.card-skeleton { display: grid; gap: 8px; }
@media (max-width: 767px) { .workspace-summary { grid-template-columns: repeat(2, minmax(0, 1fr)); } .recent-row { grid-template-columns: 1fr auto; } .recent-row .recent-meta { display: none; } }
</style>
