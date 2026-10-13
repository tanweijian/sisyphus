<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRoute, useRouter } from 'vue-router'
import { NAlert, NEmpty, NInput, NSelect, NSkeleton } from 'naive-ui'

import type { ProjectDetailResponse } from '@/api/types'
import { createPipelineRuntimeSnapshot, type PipelineRuntimeRow as Row } from '@/composables/pipelineRuntimeSnapshot'
import { formatDateTime, relativeAge, relativeAgeKey, statusBadgeClass } from '@/utils/format'

const props = defineProps<{ project: ProjectDetailResponse; refreshToken?: number }>()
const { t } = useI18n()
const route = useRoute()
const router = useRouter()

const runtime = createPipelineRuntimeSnapshot(computed(() => ({ kind: 'project' as const, project: props.project.name })))
const rows = computed(() => runtime.state.value.rows)
const loading = computed(() => runtime.state.value.loading)
const refreshing = computed(() => runtime.state.value.refreshing)
const error = computed(() => runtime.state.value.error)
const stale = computed(() => runtime.state.value.stale)
const load = () => runtime.refresh()
const search = ref(String(route.query.search ?? ''))
const status = ref(String(route.query.status ?? ''))

const statusOptions = computed(() => [
  { label: t('workspace.filterAll'), value: '' },
  { label: t('workspace.running'), value: 'running' },
  { label: t('workspace.queued'), value: 'queued' },
  { label: t('workspace.attention'), value: 'attention' },
  { label: t('workspace.other'), value: 'other' },
])

const visibleRows = computed(() => {
  const needle = search.value.trim().toLocaleLowerCase()
  const filtered = rows.value.filter((row) => {
    const current = row.latest?.status
    const matchSearch = needle === '' || row.pipeline.toLocaleLowerCase().includes(needle)
    const matchStatus = status.value === '' || (status.value === 'attention' ? current === 'failed' || current === 'timeout' : status.value === 'other' ? !['running', 'queued', 'failed', 'timeout'].includes(current ?? '') : current === status.value)
    return matchSearch && matchStatus
  })
  const rank = (row: Row) => {
    const current = row.latest?.status
    if (current === 'failed' || current === 'timeout') return 0
    if (current === 'running') return 1
    if (current === 'queued') return 2
    return 3
  }
  return filtered.sort((a, b) => rank(a) - rank(b) || a.pipeline.localeCompare(b.pipeline))
})

function syncQuery(): void {
  const query: Record<string, string> = {}
  if (search.value.trim()) query.search = search.value.trim()
  if (status.value) query.status = status.value
  void router.replace({ name: 'project-pipelines', params: { name: props.project.name }, query })
}

watch(() => route.query, (query) => {
  search.value = String(query.search ?? '')
  status.value = String(query.status ?? '')
}, { deep: true })
watch(() => props.refreshToken, () => { if (props.refreshToken != null) void load() })

function label(row: Row): string { return row.latest ? t(`buildStatus.${row.latest.status}`) : row.stale ? t('workspace.partialUpdate') : row.available ? t('workspace.notRun') : '—' }
function relative(ms: number | null | undefined): string { const age = relativeAge(ms); return t(relativeAgeKey(age), { n: age.n }) }
function openBuilds(row: Row): void { void router.push({ name: 'build-list', params: { name: row.project, pipeline: row.pipeline } }) }
</script>

<template>
  <div class="workspace-pipelines" data-testid="project-pipelines" :aria-busy="loading || refreshing">
    <div class="pipeline-toolbar">
      <n-input v-model:value="search" :placeholder="t('workspace.searchPipelines')" clearable data-testid="pipeline-search" @update:value="syncQuery" />
      <n-select v-model:value="status" :options="statusOptions" :placeholder="t('workspace.filterStatus')" data-testid="pipeline-status-filter" @update:value="syncQuery" />
    </div>
    <p v-if="refreshing || stale" role="status" aria-live="polite" data-testid="project-pipelines-runtime-status">
      {{ t(stale ? 'workspace.partialUpdate' : 'plines.runtimeRefreshing') }}
      <button v-if="stale" type="button" class="btn-outline" :disabled="refreshing" @click="load">{{ t('common.retry') }}</button>
    </p>
    <n-alert v-if="error" type="error" role="alert" data-testid="project-pipelines-error" :title="error"><button type="button" class="btn-outline" @click="load">{{ t('common.retry') }}</button>
    </n-alert>
    <div v-if="loading && rows.length === 0" class="workspace-card"><n-skeleton text :repeat="5" height="42px" /></div>
    <div v-else-if="!error && rows.length === 0" class="workspace-card"><n-empty :description="t('workspace.noPipelinesYet')" /></div>
    <div v-else-if="!error && visibleRows.length === 0" class="workspace-card"><n-empty :description="t('workspace.noMatchingPipelines')" /></div>
    <section v-else-if="rows.length > 0" class="workspace-card pipeline-table" :aria-label="t('workspace.pipelineOverview')">
      <h3>{{ t('workspace.pipelineOverview') }}</h3>
      <div class="pipeline-head"><span>{{ t('workspace.pipelineName') }}</span><span>{{ t('workspace.status') }}</span><span>{{ t('workspace.latestRun') }}</span></div>
      <div
        v-for="row in visibleRows"
        :key="row.pipeline"
        class="pipeline-row"
        role="link"
        tabindex="0"
        :aria-label="row.pipeline"
        :data-testid="`workspace-pipeline-${row.pipeline}`"
        @click="openBuilds(row)"
        @keydown.enter="openBuilds(row)"
        @keydown.space.prevent="openBuilds(row)"
      >
        <span class="pipeline-name">
          <strong>{{ row.pipeline }}</strong>
          <small v-if="row.stale" class="row-error" :title="row.error ?? undefined">{{ t('workspace.partialUpdate') }}</small>
          <small v-if="row.stale && row.updatedAt != null">
            <time :datetime="new Date(row.updatedAt).toISOString()">{{ t('workspace.updatedAt', { time: formatDateTime(row.updatedAt) }) }}</time>
          </small>
        </span>
        <span class="pipeline-status"><span class="badge" :class="statusBadgeClass(row.latest?.status ?? '')">{{ label(row) }}</span></span>
        <span class="pipeline-latest">{{ row.latest ? `#${row.latest.number} · ${relative(row.latest.finished_at ?? row.latest.started_at)}` : '—' }}</span>
      </div>
    </section>
  </div>
</template>

<style scoped>
.workspace-pipelines { display: grid; gap: 14px; }
.pipeline-toolbar { display: grid; grid-template-columns: minmax(220px, 1fr) 180px; gap: 10px; }
.workspace-card { border: 1px solid var(--sisy-color-border); border-radius: 10px; background: var(--sisy-color-card); padding: 16px; }
.pipeline-table h3 { margin: 0 6px 14px; font-size: 16px; }
.pipeline-head, .pipeline-row { display: grid; grid-template-columns: minmax(180px, 1.4fr) 130px minmax(140px, 1fr); align-items: center; gap: 12px; }
.pipeline-head { color: var(--sisy-color-text-3); font-size: 12px; padding: 0 6px 8px; }
.pipeline-row { padding: 12px 6px; border-top: 1px solid var(--sisy-color-border); cursor: pointer; }
.pipeline-row:focus-visible { outline: 2px solid var(--sisy-color-primary); outline-offset: 2px; }
.pipeline-name { color: var(--sisy-color-primary); text-align: left; }
.pipeline-name small { display: block; margin-top: 3px; }
.pipeline-name .row-error { color: var(--sisy-color-danger); }
.pipeline-latest, small { color: var(--sisy-color-text-3); font-size: 12px; }
@media (max-width: 767px) { .pipeline-toolbar { grid-template-columns: 1fr; } .pipeline-head { display: none; } .pipeline-row { grid-template-columns: 1fr auto; } .pipeline-latest { grid-column: 1 / -1; } }
</style>
