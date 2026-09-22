<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRouter } from 'vue-router'
import { NAlert, NEmpty, NSkeleton } from 'naive-ui'

import { buildsApi } from '@/api/client'
import { describeSubmitError } from '@/api/errors'
import type { BuildSummaryResponse, ProjectDetailResponse } from '@/api/types'
import { formatDateTime, formatDuration, relativeAge, relativeAgeKey } from '@/utils/format'
import StatusBadge from '@/components/StatusBadge.vue'

const props = defineProps<{ project: ProjectDetailResponse; refreshToken?: number }>()
const { t } = useI18n()
const router = useRouter()

const recent = ref<BuildSummaryResponse[]>([])
const buildTotal = ref(0)
const buildsLoading = ref(true)
const buildsError = ref('')
const lastUpdated = ref<number | null>(null)
let timer: ReturnType<typeof setInterval> | null = null

const hasLive = computed(() => recent.value.some((row) => ['queued', 'running'].includes(row.status)))

const latestExecutionAt = computed<number | null>(() => {
  const timestamps = recent.value.flatMap((row) => [row.updated_at, row.finished_at, row.started_at])
    .filter((timestamp): timestamp is number => timestamp != null && Number.isFinite(timestamp))
  return timestamps.length > 0 ? Math.max(...timestamps) : null
})

function statusLabel(status: string | undefined): string {
  return status ? t(`buildStatus.${status}`) : t('workspace.notRun')
}

function relativeTime(ms: number | null | undefined): string {
  const age = relativeAge(ms ?? null)
  return t(relativeAgeKey(age), { n: age.n })
}

function openBuild(row: BuildSummaryResponse): void {
  void router.push({ name: 'build-detail', params: { name: props.project.name, pipeline: row.pipeline_name, number: String(row.number) } })
}

async function loadBuilds(): Promise<void> {
  buildsLoading.value = true
  buildsError.value = ''
  try {
    const result = await buildsApi.listProject(props.project.name, { page: 1, limit: 5 })
    recent.value = result.items
    buildTotal.value = result.total
    lastUpdated.value = Date.now()
  } catch (err) {
    buildsError.value = describeSubmitError(err)
  } finally {
    buildsLoading.value = false
  }
}

async function refreshLive(): Promise<void> {
  if (document.visibilityState === 'visible' && hasLive.value) await loadBuilds()
}

onMounted(() => {
  void loadBuilds()
  timer = setInterval(() => void refreshLive(), 5000)
})
watch(() => props.refreshToken, () => { if (props.refreshToken != null) void loadBuilds() })
onBeforeUnmount(() => { if (timer != null) clearInterval(timer) })
</script>

<template>
  <div class="workspace-overview" data-testid="project-overview">
    <section class="project-context" :aria-label="t('workspace.projectSnapshot')" data-testid="overview-project-context">
      <h3>{{ t('workspace.projectSnapshot') }}</h3>
      <dl class="project-context-details">
        <div class="project-context-item" data-testid="overview-created-at">
          <dt>{{ t('workspace.createdAt') }}</dt>
          <dd>{{ formatDateTime(project.created_at) }}</dd>
        </div>
        <div class="project-context-item" data-testid="overview-pipeline-total">
          <dt>{{ t('workspace.pipelineTotal') }}</dt>
          <dd>{{ project.pipeline_count }}</dd>
        </div>
        <div class="project-context-item" data-testid="overview-build-total">
          <dt>{{ t('workspace.buildTotal') }}</dt>
          <dd>{{ buildTotal }}</dd>
        </div>
        <div class="project-context-item" data-testid="overview-latest-execution">
          <dt>{{ t('workspace.latestExecution') }}</dt>
          <dd>{{ latestExecutionAt != null ? formatDateTime(latestExecutionAt) : t('workspace.noExecutionsYet') }}</dd>
        </div>
      </dl>
    </section>
    <section class="workspace-card" :aria-label="t('workspace.recentBuilds')">
      <div class="workspace-card-header">
        <div>
          <h3>{{ t('workspace.recentBuilds') }}</h3>
          <p class="workspace-card-subtitle">{{ t('workspace.recentBuildsHint') }}</p>
        </div>
        <router-link class="card-link" :to="{ name: 'project-builds', params: { name: project.name } }">{{ t('workspace.viewAllBuilds') }}</router-link>
      </div>
      <n-alert v-if="buildsError" type="error" role="alert" data-testid="overview-builds-error" :title="buildsError"><button type="button" class="btn-outline" @click="loadBuilds">{{ t('common.retry') }}</button>
      </n-alert>
      <div v-if="buildsLoading && recent.length === 0" class="card-skeleton"><n-skeleton text :repeat="5" height="36px" /></div>
      <n-empty v-else-if="recent.length === 0 && !buildsError" :description="t('workspace.noBuildsYet')" data-testid="overview-no-builds" />
      <div v-else-if="recent.length > 0" class="recent-list">
        <div class="recent-head">
          <span class="recent-pipeline">{{ t('workspace.pipelineName') }}</span>
          <span class="recent-number">{{ t('workspace.buildNumber') }}</span>
          <span class="recent-status">{{ t('workspace.status') }}</span>
          <span class="recent-trigger">{{ t('workspace.trigger') }}</span>
          <span class="recent-trigger-by">{{ t('workspace.triggerBy') }}</span>
          <span class="recent-duration">{{ t('workspace.duration') }}</span>
          <span class="recent-updated">{{ t('workspace.updated') }}</span>
        </div>
        <button v-for="row in recent" :key="`${row.pipeline_name}-${row.number}-${row.attempt}`" type="button" class="recent-row" :data-testid="`recent-build-${row.pipeline_name}-${row.number}`" @click="openBuild(row)">
          <span class="recent-pipeline">{{ row.pipeline_name }}</span>
          <span class="recent-number">#{{ row.number }}</span>
          <span class="recent-status"><StatusBadge :status="row.status" :label="statusLabel(row.status)" /></span>
          <span class="recent-meta recent-trigger">{{ t(`triggerSource.${row.trigger}`) }}</span>
          <span class="recent-meta recent-trigger-by">{{ row.trigger_by || '—' }}</span>
          <span class="recent-meta recent-duration">{{ formatDuration(row.started_at == null ? null : (row.finished_at ?? Date.now()) - row.started_at) }}</span>
          <span class="recent-meta recent-updated">{{ relativeTime(row.updated_at) }}</span>
        </button>
      </div>
      <p v-if="lastUpdated" class="updated-note" role="status">{{ t('workspace.updatedAt', { time: relativeTime(lastUpdated) }) }}</p>
    </section>
  </div>
</template>

<style scoped>
.workspace-overview { display: grid; gap: 16px; }
.project-context { display: grid; gap: 16px; width: 100%; padding: 18px 20px; border: 1px solid var(--sisy-color-border); border-radius: 10px; background: var(--sisy-color-surface); }
.project-context h3 { margin: 0; font-size: 15px; }
.project-context-details { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 0; margin: 0; }
.project-context-item { display: grid; gap: 6px; min-width: 0; padding: 0 20px; border-left: 1px solid var(--sisy-color-border); }
.project-context-item:first-child { padding-left: 0; border-left: 0; }
.project-context-item dt { color: var(--sisy-color-text-secondary); font-size: 11px; }
.project-context-item dd { margin: 0; font-size: 15px; font-weight: 600; overflow-wrap: anywhere; }
.workspace-card { border: 1px solid var(--sisy-color-border); border-radius: 10px; background: var(--sisy-color-surface); padding: 18px; }
.workspace-card-header { display: flex; align-items: center; justify-content: space-between; gap: 20px; margin-bottom: 12px; }
.workspace-card h3 { margin: 0; font-size: 16px; }
.workspace-card-subtitle { margin: 4px 0 0; color: var(--sisy-color-text-secondary); font-size: 12px; }
.recent-list { display: grid; }
.recent-list { overflow-x: auto; }
.recent-head, .recent-row { min-width: 760px; display: grid; grid-template-columns: minmax(180px, 1fr) 72px 100px 90px 110px 90px 100px; align-items: center; gap: 12px; }
.recent-head { min-height: 40px; padding: 0 12px; border-top: 1px solid var(--sisy-color-border); border-bottom: 1px solid var(--sisy-color-border); color: var(--sisy-color-text-secondary); font-size: 12px; font-weight: 500; }
.recent-row { width: 100%; min-height: 58px; padding: 0 12px; border: 0; border-bottom: 1px solid var(--sisy-color-border); background: none; color: inherit; text-align: left; cursor: pointer; }
.recent-row:last-child { border-bottom: 0; }
.recent-row:hover, .recent-row:focus-visible { position: relative; z-index: 1; background: var(--sisy-color-surface); box-shadow: inset 0 0 0 1px var(--sisy-color-primary); }
.recent-pipeline { min-width: 0; overflow: hidden; color: var(--sisy-color-text); font-size: 15px; font-weight: 700; text-overflow: ellipsis; white-space: nowrap; }
.recent-head .recent-pipeline { color: var(--sisy-color-text-secondary); font-size: 12px; font-weight: 500; }
.recent-number { color: var(--sisy-color-text-secondary); font-size: 13px; font-variant-numeric: tabular-nums; }
.recent-status { display: flex; }
.recent-trigger { color: var(--sisy-color-text-secondary); }
.recent-meta, .updated-note { color: var(--sisy-color-text-secondary); font-size: 12px; }
.updated-note { margin: 12px 0 0; }
.card-skeleton { display: grid; gap: 8px; }
@media (max-width: 900px) {
  .recent-head, .recent-row { min-width: 680px; grid-template-columns: minmax(160px, 1fr) 68px 96px 84px 100px 86px; }
  .recent-head .recent-updated, .recent-row .recent-updated { display: none; }
}
@media (max-width: 767px) {
  .project-context { padding: 14px; }
  .project-context-details { grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 14px 0; }
  .project-context-item { min-width: 0; padding: 0 14px; }
  .project-context-item:nth-child(odd) { padding-left: 0; border-left: 0; }
  .workspace-card { padding: 14px; }
  .workspace-card-header { align-items: flex-start; }
  .recent-head, .recent-row { min-width: 520px; grid-template-columns: minmax(150px, 1fr) 64px 92px 80px; gap: 8px; }
  .recent-head .recent-trigger-by, .recent-row .recent-trigger-by,
  .recent-head .recent-duration, .recent-row .recent-duration,
  .recent-head .recent-updated, .recent-row .recent-updated { display: none; }
}
</style>
