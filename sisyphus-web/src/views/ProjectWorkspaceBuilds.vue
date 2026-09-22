<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRoute, useRouter } from 'vue-router'
import { NAlert, NEmpty, NPagination, NSelect, NSkeleton } from 'naive-ui'

import { buildsApi, pipelinesApi } from '@/api/client'
import { describeSubmitError } from '@/api/errors'
import type { BuildStatusDto, BuildSummaryResponse, ProjectDetailResponse } from '@/api/types'
import { formatDuration, relativeAge, relativeAgeKey } from '@/utils/format'
import StatusBadge from '@/components/StatusBadge.vue'

const props = defineProps<{ project: ProjectDetailResponse; refreshToken?: number }>()
const { t } = useI18n()
const route = useRoute()
const router = useRouter()

const items = ref<BuildSummaryResponse[]>([])
const total = ref(0)
const page = ref(Number(route.query.page ?? 1) || 1)
const pipeline = ref(String(route.query.pipeline ?? ''))
const status = ref<BuildStatusDto | ''>((String(route.query.status ?? '') as BuildStatusDto | '') || '')
const pipelines = ref<string[]>([])
const pipelinesError = ref('')
const loading = ref(true)
const error = ref('')
const lastSuccessfulAt = ref<number | null>(null)
const limit = 20
let loadRequestId = 0
let lastSuccessfulQueryKey: string | null = null

const pipelineOptions = computed(() => [{ label: t('workspace.allPipelines'), value: '' }, ...pipelines.value.map((value) => ({ label: value, value }))])
const statusOptions = computed(() => [
  { label: t('workspace.allStatuses'), value: '' },
  ...(['queued', 'running', 'succeeded', 'failed', 'cancelled', 'timeout'] as BuildStatusDto[]).map((value) => ({ label: t(`buildStatus.${value}`), value })),
])
const pages = computed(() => Math.max(1, Math.ceil(total.value / limit)))

function syncQuery(next: Partial<{ page: number; pipeline: string; status: BuildStatusDto | '' }> = {}): void {
  page.value = next.page ?? page.value
  pipeline.value = next.pipeline ?? pipeline.value
  status.value = next.status ?? status.value
  const query: Record<string, string> = {}
  if (pipeline.value) query.pipeline = pipeline.value
  if (status.value) query.status = status.value
  if (page.value > 1) query.page = String(page.value)
  void router.replace({ name: 'project-builds', params: { name: props.project.name }, query })
  void load()
}

function relative(ms: number | null | undefined): string { const age = relativeAge(ms); return t(relativeAgeKey(age), { n: age.n }) }
function openBuild(row: BuildSummaryResponse): void { void router.push({ name: 'build-detail', params: { name: props.project.name, pipeline: row.pipeline_name, number: String(row.number) } }) }
function currentQueryKey(): string { return [props.project.name, page.value, pipeline.value, status.value].join('\u0000') }

async function load(): Promise<void> {
  const requestId = ++loadRequestId
  const queryKey = currentQueryKey()
  if (lastSuccessfulQueryKey !== queryKey) {
    items.value = []
    total.value = 0
    lastSuccessfulAt.value = null
  }
  loading.value = true
  error.value = ''
  try {
    const result = await buildsApi.listProject(props.project.name, { page: page.value, limit, pipeline: pipeline.value, status: status.value })
    if (requestId !== loadRequestId) return
    items.value = result.items
    total.value = result.total
    lastSuccessfulAt.value = Date.now()
    lastSuccessfulQueryKey = queryKey
  } catch (err) {
    if (requestId === loadRequestId) error.value = describeSubmitError(err)
  } finally {
    if (requestId === loadRequestId) loading.value = false
  }
}

async function loadPipelines(): Promise<void> {
  pipelinesError.value = ''
  try {
    const result = await pipelinesApi.list()
    pipelines.value = result.items.filter((item) => item.project === props.project.name).map((item) => item.pipeline).sort((a, b) => a.localeCompare(b))
  } catch (err) {
    pipelinesError.value = describeSubmitError(err)
  }
}

watch(() => route.query, (query) => {
  const nextPage = Number(query.page ?? 1) || 1
  const nextPipeline = String(query.pipeline ?? '')
  const nextStatus = (String(query.status ?? '') as BuildStatusDto | '') || ''
  if (nextPage !== page.value || nextPipeline !== pipeline.value || nextStatus !== status.value) {
    page.value = nextPage; pipeline.value = nextPipeline; status.value = nextStatus; void load()
  }
}, { deep: true })
watch(() => props.refreshToken, () => { if (props.refreshToken != null) void load() })

onMounted(() => { void load(); void loadPipelines() })
</script>

<template>
  <div class="workspace-builds" data-testid="project-builds">
    <div class="build-toolbar">
      <n-select v-model:value="pipeline" :options="pipelineOptions" data-testid="build-pipeline-filter" @update:value="(value: string) => syncQuery({ pipeline: value, page: 1 })" />
      <n-select v-model:value="status" :options="statusOptions" data-testid="build-status-filter" @update:value="(value: BuildStatusDto | '') => syncQuery({ status: value, page: 1 })" />
    </div>
    <n-alert
      v-if="pipelinesError"
      type="warning"
      role="alert"
      data-testid="project-build-pipelines-error"
      :title="t('workspace.pipelineFilterError')"
    >
      <p class="stale-error">{{ pipelinesError }}</p>
      <button type="button" class="btn-outline" @click="loadPipelines">{{ t('common.retry') }}</button>
    </n-alert>
    <n-alert
      v-if="error"
      type="error"
      role="alert"
      :data-testid="lastSuccessfulAt != null ? 'project-builds-stale' : 'project-builds-error'"
      :title="lastSuccessfulAt != null ? t('workspace.partialUpdate') : error"
    >
      <template v-if="lastSuccessfulAt != null">
        <p class="stale-error">{{ error }}</p>
        <small>{{ t('workspace.updatedAt', { time: relative(lastSuccessfulAt) }) }}</small>
      </template>
      <button type="button" class="btn-outline" @click="load">{{ t('common.retry') }}</button>
    </n-alert>
    <section class="workspace-card" :aria-label="t('workspace.builds')">
      <div
        v-if="loading && items.length === 0"
        class="card-skeleton"
        data-testid="project-builds-skeleton"
      >
        <n-skeleton text :repeat="6" height="40px" />
      </div>
      <n-empty v-else-if="items.length === 0 && !error" :description="t('workspace.noBuildsYet')" data-testid="project-builds-empty" />
      <template v-else>
        <div v-if="items.length" class="build-head"><span>{{ t('workspace.pipelineName') }}</span><span>{{ t('workspace.buildNumber') }}</span><span>{{ t('workspace.status') }}</span><span>{{ t('workspace.trigger') }}</span><span>{{ t('workspace.triggerBy') }}</span><span>{{ t('workspace.updated') }}</span><span>{{ t('workspace.duration') }}</span></div>
        <button v-for="row in items" :key="`${row.pipeline_name}-${row.number}-${row.attempt}`" type="button" class="build-row" :data-testid="`project-build-row-${row.pipeline_name}-${row.number}`" @click="openBuild(row)">
          <span><strong>{{ row.pipeline_name }}</strong></span>
          <span class="build-number">#{{ row.number }}</span>
          <span><StatusBadge :status="row.status" :label="t(`buildStatus.${row.status}`)" /></span>
          <span>{{ t(`triggerSource.${row.trigger}`) }}</span>
          <span>{{ row.trigger_by || '—' }}</span>
          <span>{{ relative(row.updated_at) }}</span>
          <span>{{ formatDuration(row.started_at == null ? null : (row.finished_at ?? Date.now()) - row.started_at) }}</span>
        </button>
        <div v-if="items.length" class="build-footer"><span>{{ t('workspace.totalBuilds', { n: total }) }}</span><n-pagination :page="page" :page-count="pages" @update:page="(value: number) => syncQuery({ page: value })" /></div>
      </template>
    </section>
  </div>
</template>

<style scoped>
.workspace-builds { display: grid; gap: 14px; }
.build-toolbar { display: grid; grid-template-columns: 1fr 220px; gap: 10px; }
.stale-error { margin: 0 0 4px; }
.workspace-card { border: 1px solid var(--sisy-color-border); border-radius: 10px; background: var(--sisy-color-card); padding: 16px; overflow-x: auto; }
.build-head, .build-row { min-width: 850px; display: grid; grid-template-columns: 34fr 7fr 12fr 9fr 12fr 15fr 11fr; align-items: center; column-gap: 8px; }
.build-head { color: var(--sisy-color-text-3); font-size: 12px; padding: 0 10px 9px; }
.build-row { width: 100%; padding: 12px 10px; border: 0; border-top: 1px solid var(--sisy-color-border); background: none; color: inherit; text-align: left; cursor: pointer; }
.build-row:hover { background: var(--sisy-color-hover); }
.build-number { color: var(--sisy-color-text-secondary); font-variant-numeric: tabular-nums; }
.build-footer { min-width: 850px; display: flex; justify-content: space-between; align-items: center; padding-top: 14px; color: var(--sisy-color-text-3); font-size: 12px; }
@media (max-width: 767px) { .build-toolbar { grid-template-columns: 1fr; } }
</style>
