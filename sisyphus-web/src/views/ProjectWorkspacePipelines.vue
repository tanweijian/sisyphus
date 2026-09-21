<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRoute, useRouter } from 'vue-router'
import { NAlert, NButton, NDropdown, NFormItem, NInput, NInputNumber, NModal, NSelect, NSkeleton, NSwitch } from 'naive-ui'

import { buildsApi, pipelinesApi } from '@/api/client'
import { describeActionError, describeSubmitError } from '@/api/errors'
import type { LatestBuildRef, ModelParameterDecl, ModelPipeline, PipelineStatsResponse, ProjectDetailResponse } from '@/api/types'
import { relativeAge, relativeAgeKey, statusBadgeClass } from '@/utils/format'

const props = defineProps<{ project: ProjectDetailResponse; refreshToken?: number }>()
const { t } = useI18n()
const route = useRoute()
const router = useRouter()

interface Row { name: string; stats: PipelineStatsResponse | null; error?: string }
const rows = ref<Row[]>([])
const loading = ref(true)
const error = ref('')
const acting = ref('')
const search = ref(String(route.query.search ?? ''))
const status = ref(String(route.query.status ?? ''))
const paramsRow = ref<Row | null>(null)
const params = ref<ModelParameterDecl[]>([])
const paramValues = ref<Record<string, string | number | boolean>>({})
const paramError = ref('')
const definitionError = ref('')
let timer: ReturnType<typeof setInterval> | null = null
const canOperate = computed(() => props.project.effective_role === 'runner' || props.project.effective_role === 'admin')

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
    const current = row.stats?.latest_build?.status
    const matchSearch = needle === '' || row.name.toLocaleLowerCase().includes(needle)
    const matchStatus = status.value === '' || (status.value === 'attention' ? current === 'failed' || current === 'timeout' : status.value === 'other' ? !['running', 'queued', 'failed', 'timeout'].includes(current ?? '') : current === status.value)
    return matchSearch && matchStatus
  })
  const rank = (row: Row) => {
    const current = row.stats?.latest_build?.status
    if (current === 'failed' || current === 'timeout') return 0
    if (current === 'running') return 1
    if (current === 'queued') return 2
    return 3
  }
  return filtered.sort((a, b) => rank(a) - rank(b) || a.name.localeCompare(b.name))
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

function latest(row: Row): LatestBuildRef | null { return row.stats?.latest_build ?? null }
function label(row: Row): string { return latest(row) ? t(`buildStatus.${latest(row)!.status}`) : row.error ? t('workspace.partialUpdate') : t('workspace.notRun') }
function relative(ms: number | null | undefined): string { const age = relativeAge(ms); return t(relativeAgeKey(age), { n: age.n }) }
function openBuilds(row: Row): void { void router.push({ name: 'build-list', params: { name: props.project.name, pipeline: row.name } }) }

async function load(): Promise<void> {
  loading.value = true
  error.value = ''
  try {
    const list = await pipelinesApi.list()
    const mine = list.items.filter((item) => item.project === props.project.name)
    const previous = new Map(rows.value.map((row) => [row.name, row.stats]))
    rows.value = await Promise.all(mine.map(async (item): Promise<Row> => {
      try { return { name: item.pipeline, stats: await pipelinesApi.stats(props.project.name, item.pipeline, 20) } }
      catch (err) { return { name: item.pipeline, stats: previous.get(item.pipeline) ?? null, error: describeSubmitError(err) } }
    }))
  } catch (err) { error.value = describeSubmitError(err) }
  finally { loading.value = false }
}

async function refreshLive(): Promise<void> {
  if (document.visibilityState === 'visible' && rows.value.some((row) => ['queued', 'running'].includes(latest(row)?.status ?? ''))) await load()
}

async function execute(row: Row, overrides: Record<string, string | number | boolean> = {}): Promise<boolean> {
  const current = latest(row)
  try {
    if (current?.status === 'queued' || current?.status === 'running') {
      await buildsApi.cancel(props.project.name, row.name, current.number)
    } else {
      await buildsApi.trigger(props.project.name, row.name, { params: Object.fromEntries(Object.entries(overrides).map(([key, value]) => [key, String(value)])), branch: props.project.default_branch })
    }
    await load()
    return true
  } catch (err) { error.value = describeActionError(err); return false }
}

async function submit(row: Row, overrides: Record<string, string | number | boolean> = {}): Promise<boolean> {
  if (acting.value !== '') return false
  acting.value = row.name
  try { return await execute(row, overrides) }
  finally { acting.value = '' }
}

const parameterTrigger = ref<HTMLElement | null>(null)

function restoreParameterFocus(): void {
  const trigger = parameterTrigger.value
  if (trigger == null) return
  // Naive UI releases its focus guards just after `after-leave`; defer one task
  // so the guard cannot immediately steal focus back from the trigger.
  window.setTimeout(() => trigger.focus(), 0)
}

async function chooseRun(row: Row, event?: Event): Promise<void> {
  if (acting.value !== '') return
  // Event.currentTarget is cleared by the browser once the async handler yields;
  // capture the trigger before loading the definition so the parameter dialog
  // can restore focus when it closes.
  const candidate = event?.currentTarget ?? event?.target ?? document.activeElement
  const trigger = candidate instanceof HTMLElement
    ? (candidate.closest('button') ?? candidate)
    : null
  if (latest(row)?.status === 'queued' || latest(row)?.status === 'running') { await submit(row); return }
  acting.value = row.name
  definitionError.value = ''
  try {
    const definition = await pipelinesApi.getDefinition(props.project.name, row.name)
    const pipeline = (definition.definition ?? {}) as ModelPipeline
    const declarations = pipeline.parameters ?? []
    if (declarations.length === 0) { await execute(row); return }
    params.value = declarations
    paramValues.value = Object.fromEntries(declarations.map((item) => [item.name, item.default ?? (item.type === 'bool' ? false : '')]))
    paramError.value = ''
    parameterTrigger.value = trigger
    paramsRow.value = row
  } catch (err) { definitionError.value = describeSubmitError(err) }
  finally { acting.value = '' }
}

async function submitParameters(): Promise<void> {
  if (!paramsRow.value || acting.value !== '') return
  paramError.value = ''
  for (const item of params.value) if (item.required && (paramValues.value[item.name] == null || paramValues.value[item.name] === '')) { paramError.value = t('workspace.parameterRequired', { name: item.name }); return }
  const row = paramsRow.value
  if (await submit(row, paramValues.value)) paramsRow.value = null
  else paramError.value = error.value
}

async function rerun(row: Row): Promise<void> {
  const current = latest(row)
  if (current?.status !== 'failed' || acting.value !== '') return
  acting.value = row.name
  try { await buildsApi.rerun(props.project.name, row.name, current.number, { mode: 'from_failed' }); await load() }
  catch (err) { error.value = describeActionError(err) }
  finally { acting.value = '' }
}

function moreOptions(row: Row) {
  const options = [] as { label: string; key: string }[]
  if (props.project.effective_role === 'admin') options.push({ label: t('workspace.editPipeline'), key: 'edit' })
  if (latest(row)?.status === 'failed' && (props.project.effective_role === 'runner' || props.project.effective_role === 'admin')) options.push({ label: t('workspace.rerunFailed'), key: 'rerun' })
  return options
}
function selectMore(key: string, row: Row): void {
  if (key === 'edit') void router.push({ name: 'pipeline-edit', params: { name: props.project.name, pipeline: row.name } })
  if (key === 'rerun') void rerun(row)
}

onMounted(() => { void load(); timer = setInterval(() => void refreshLive(), 5000) })
onBeforeUnmount(() => { if (timer != null) clearInterval(timer) })
</script>

<template>
  <div class="workspace-pipelines" data-testid="project-pipelines">
    <div class="pipeline-toolbar">
      <n-input v-model:value="search" :placeholder="t('workspace.searchPipelines')" clearable data-testid="pipeline-search" @update:value="syncQuery" />
      <n-select v-model:value="status" :options="statusOptions" :placeholder="t('workspace.filterStatus')" data-testid="pipeline-status-filter" @update:value="syncQuery" />
    </div>
    <n-alert v-if="error" type="error" role="alert" data-testid="project-pipelines-error" :title="error"><button type="button" class="btn-outline" @click="load">{{ t('common.retry') }}</button>
    </n-alert>
    <div v-if="loading && rows.length === 0" class="workspace-card"><n-skeleton text :repeat="5" height="42px" /></div>
    <div v-else-if="!error && rows.length === 0" class="workspace-card"><n-empty :description="t('workspace.noPipelinesYet')" /></div>
    <div v-else-if="!error && visibleRows.length === 0" class="workspace-card"><n-empty :description="t('workspace.noMatchingPipelines')" /></div>
    <section v-else-if="rows.length > 0" class="workspace-card pipeline-table" :aria-label="t('workspace.pipelines')">
      <div class="pipeline-head"><span>{{ t('workspace.pipelineName') }}</span><span>{{ t('workspace.status') }}</span><span>{{ t('workspace.latestRun') }}</span><span /></div>
      <div
        v-for="row in visibleRows"
        :key="row.name"
        class="pipeline-row"
        role="link"
        tabindex="0"
        :aria-label="row.name"
        :data-testid="`workspace-pipeline-${row.name}`"
        @click="openBuilds(row)"
        @keydown.enter="openBuilds(row)"
        @keydown.space.prevent="openBuilds(row)"
      >
        <button type="button" class="pipeline-name" @click.stop="openBuilds(row)"><strong>{{ row.name }}</strong><small v-if="row.error" class="row-error">{{ t('workspace.partialUpdate') }}</small></button>
        <span class="pipeline-status"><span class="badge" :class="statusBadgeClass(latest(row)?.status ?? '')">{{ label(row) }}</span></span>
        <span class="pipeline-latest">{{ latest(row) ? `#${latest(row)!.number} · ${relative(latest(row)!.finished_at ?? latest(row)!.started_at)}` : '—' }}</span>
        <div class="pipeline-actions" @click.stop @keydown.stop>
          <template v-if="canOperate">
            <n-popconfirm v-if="latest(row)?.status === 'queued' || latest(row)?.status === 'running'" :positive-text="t('workspace.stop')" :negative-text="t('common.cancel')" @positive-click="submit(row)">
              <template #trigger><n-button type="error" size="small" :loading="acting === row.name" :disabled="acting !== ''">{{ t('workspace.stop') }} #{{ latest(row)?.number }}
              </n-button></template>
              {{ t('workspace.stopConfirm', { number: latest(row)?.number }) }}
            </n-popconfirm>
            <n-button v-else type="primary" size="small" :loading="acting === row.name" :disabled="acting !== ''" @click="chooseRun(row, $event)">{{ t('workspace.run') }}</n-button>
          </template>
          <n-dropdown v-if="moreOptions(row).length" trigger="click" :options="moreOptions(row)" @select="(key: string) => selectMore(key, row)">
            <n-button quaternary size="small" data-testid="pipeline-more">{{ t('workspace.more') }}</n-button>
          </n-dropdown>
        </div>
      </div>
    </section>

    <n-modal :show="paramsRow != null" preset="card" :title="t('workspace.runParameters')" style="width: min(520px, calc(100vw - 32px))" @update:show="(show: boolean) => { if (!show) paramsRow = null }" @after-leave="restoreParameterFocus">
      <div class="parameter-form">
        <n-alert v-if="paramError" type="error" role="alert">{{ paramError }}
        </n-alert>
        <n-form-item v-for="item in params" :key="item.name" :label="item.name">
          <n-select v-if="item.type === 'enum'" :value="String(paramValues[item.name] ?? '')" :options="(item.choices ?? []).map((value) => ({ label: value, value }))" @update:value="(value: string | number | null) => { paramValues[item.name] = value ?? '' }" />
          <n-switch v-else-if="item.type === 'bool'" :value="Boolean(paramValues[item.name])" @update:value="(value: boolean) => { paramValues[item.name] = value }" />
          <n-input-number v-else-if="item.type === 'number'" :value="typeof paramValues[item.name] === 'number' ? paramValues[item.name] as number : null" @update:value="(value: number | null) => { paramValues[item.name] = value ?? '' }" />
          <n-input v-else :value="String(paramValues[item.name] ?? '')" @update:value="(value: string) => { paramValues[item.name] = value }" />
        </n-form-item>
        <div class="modal-actions"><n-button @click="paramsRow = null">{{ t('common.cancel') }}</n-button><n-button type="primary" :loading="acting !== ''" @click="submitParameters">{{ t('workspace.run') }}</n-button></div>
      </div>
    </n-modal>
    <n-alert v-if="definitionError" type="error" role="alert" class="definition-error">{{ definitionError }}
    </n-alert>
  </div>
</template>

<style scoped>
.workspace-pipelines { display: grid; gap: 14px; }
.pipeline-toolbar { display: grid; grid-template-columns: minmax(220px, 1fr) 180px; gap: 10px; }
.workspace-card { border: 1px solid var(--sisy-color-border); border-radius: 10px; background: var(--sisy-color-card); padding: 16px; }
.pipeline-head, .pipeline-row { display: grid; grid-template-columns: minmax(180px, 1.4fr) 130px minmax(140px, 1fr) auto; align-items: center; gap: 12px; }
.pipeline-head { color: var(--sisy-color-text-3); font-size: 12px; padding: 0 6px 8px; }
.pipeline-row { padding: 12px 6px; border-top: 1px solid var(--sisy-color-border); cursor: pointer; }
.pipeline-row:focus-visible { outline: 2px solid var(--sisy-color-primary); outline-offset: 2px; }
.pipeline-name { border: 0; background: none; color: var(--sisy-color-primary); text-align: left; cursor: pointer; }
.pipeline-name small { display: block; color: var(--sisy-color-danger); margin-top: 3px; }
.pipeline-actions { display: flex; align-items: center; justify-content: flex-end; gap: 4px; }
.pipeline-latest, small { color: var(--sisy-color-text-3); font-size: 12px; }
.parameter-form { display: grid; gap: 10px; }
.modal-actions { display: flex; justify-content: flex-end; gap: 8px; }
@media (max-width: 767px) { .pipeline-toolbar { grid-template-columns: 1fr; } .pipeline-head { display: none; } .pipeline-row { grid-template-columns: 1fr auto; } .pipeline-status, .pipeline-latest { grid-column: 1; } .pipeline-actions { grid-column: 2; grid-row: 1 / span 2; } }
</style>
