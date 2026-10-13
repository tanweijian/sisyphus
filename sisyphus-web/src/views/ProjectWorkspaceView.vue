<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { NAlert, NButton, NIcon, NSkeleton } from 'naive-ui'
import {
  BuildOutline,
  GitBranch,
  GitNetworkOutline,
  HomeOutline,
  OpenOutline,
  RefreshOutline,
  SettingsOutline,
} from '@vicons/ionicons5'

import { projectsApi } from '@/api/client'
import { describeSubmitError } from '@/api/errors'
import { ApiError } from '@/api/http'
import type { ProjectDetailResponse } from '@/api/types'
import ProjectWorkspaceOverview from './ProjectWorkspaceOverview.vue'
import ProjectWorkspacePipelines from './ProjectWorkspacePipelines.vue'
import ProjectWorkspaceBuilds from './ProjectWorkspaceBuilds.vue'
import ProjectWorkspaceSettings from './ProjectWorkspaceSettings.vue'
import PipelineCreateDialog from '@/components/PipelineCreateDialog.vue'

const { t } = useI18n()
const route = useRoute()
const router = useRouter()

const projectName = computed(() => String(route.params.name ?? ''))
const project = ref<ProjectDetailResponse | null>(null)
const loading = ref(true)
const error = ref('')
const notFound = ref(false)
const refreshToken = ref(0)
const showCreate = computed(() => route.query.create === '1')
let projectRequestSequence = 0

const scmLabel = computed(() => {
  const type = project.value?.scm_type
  if (type === 'none') return t('projects.scmNone')
  return type?.toUpperCase() ?? ''
})

async function loadProject(): Promise<void> {
  const sequence = ++projectRequestSequence
  // Keep the active section mounted during a manual refresh so its snapshot
  // can retain known rows and display partial failures.
  loading.value = project.value == null
  error.value = ''
  notFound.value = false
  try {
    const result = await projectsApi.get(projectName.value)
    if (sequence !== projectRequestSequence) return
    project.value = result
  } catch (err) {
    if (sequence !== projectRequestSequence) return
    project.value = null
    if (err instanceof ApiError && err.status === 404) notFound.value = true
    else error.value = describeSubmitError(err)
  } finally {
    if (sequence === projectRequestSequence) loading.value = false
  }
}

async function refreshProject(): Promise<void> {
  refreshToken.value += 1
  await loadProject()
}

function closeCreate(): void {
  const query = { ...route.query }
  delete query.create
  void router.replace({ path: route.path, query })
}

const section = computed(() => {
  switch (route.name) {
    case 'project-pipelines':
      return 'pipelines'
    case 'project-builds':
      return 'builds'
    case 'project-settings':
      return 'settings'
    default:
      return 'overview'
  }
})

const sectionComponent = computed(() => {
  switch (section.value) {
    case 'pipelines':
      return ProjectWorkspacePipelines
    case 'builds':
      return ProjectWorkspaceBuilds
    case 'settings':
      return ProjectWorkspaceSettings
    default:
      return ProjectWorkspaceOverview
  }
})

onMounted(() => void loadProject())
onBeforeUnmount(() => { ++projectRequestSequence })
watch(projectName, (name, previousName) => {
  project.value = null
  if (previousName && name !== previousName && route.name === 'project-pipelines') {
    const query = { ...route.query }
    delete query.search
    delete query.status
    void router.replace({ name: 'project-pipelines', params: { name }, query })
  }
  void loadProject()
})
</script>

<template>
  <div class="project-workspace-page">
    <div v-if="loading" class="workspace-state" data-testid="project-workspace-skeleton">
      <n-skeleton text :repeat="1" height="34px" />
      <n-skeleton text :repeat="2" height="52px" />
      <n-skeleton text :repeat="5" height="76px" />
    </div>

    <div v-else-if="notFound" class="workspace-state" data-testid="project-workspace-notfound">
      <n-alert type="error" :title="t('projects.notFound')" role="alert" />
      <router-link class="card-link" :to="{ name: 'projects' }">{{ t('routes.projects') }}</router-link>
    </div>

    <div v-else-if="error" class="workspace-state" data-testid="project-workspace-error">
      <n-alert type="error" :title="error" role="alert">
        <n-button data-testid="project-workspace-retry" @click="loadProject">
          <template #icon><n-icon :component="RefreshOutline" /></template>
          {{ t('common.retry') }}
        </n-button>
      </n-alert>
    </div>

    <div v-else-if="project" class="workspace-shell" data-testid="project-workspace">
      <nav class="breadcrumb" :aria-label="t('workspace.breadcrumb')">
        <router-link :to="{ name: 'projects' }">{{ t('routes.projects') }}</router-link>
        <span class="breadcrumb-sep">/</span>
        <span class="breadcrumb-current">{{ project.name }}</span>
      </nav>

      <header class="workspace-header">
        <div>
          <div class="workspace-title-row">
            <h1 class="page-title" data-testid="workspace-project-title">{{ project.name }}</h1>
            <span class="scm-badge" data-testid="workspace-scm-badge">
              <n-icon :component="GitBranch" aria-hidden="true" />
              <span>{{ scmLabel }}</span>
            </span>
          </div>
          <div class="workspace-repository" data-testid="workspace-repository">
            <span class="workspace-repository-label">{{ t('workspace.repository') }}</span>
            <a
              v-if="project.scm_url"
              class="workspace-repo-link"
              :href="project.scm_url"
              :title="project.scm_url"
              :aria-label="project.scm_url"
              target="_blank"
              rel="noreferrer"
              data-testid="workspace-repo-link"
            >
              <span class="workspace-repo-url">{{ project.scm_url }}</span>
              <n-icon :component="OpenOutline" aria-hidden="true" />
            </a>
            <span v-else class="workspace-repo-link workspace-repo-link--empty">{{ t('projects.scmNone') }}</span>
          </div>
        </div>
      </header>

      <Teleport to=".app-topbar-right">
        <n-button
          v-if="project.effective_role === 'admin'"
          type="primary"
          data-testid="workspace-new-pipeline"
          @click="router.replace({ query: { ...route.query, create: '1' } })"
        >
          {{ t('workspace.newPipeline') }}
        </n-button>
      </Teleport>

      <div class="workspace-navigation">
        <nav class="workspace-tabs" :aria-label="t('workspace.sections')" data-testid="workspace-tabs">
          <router-link :class="{ active: section === 'overview' }" :to="{ name: 'project-detail', params: { name: project.name } }">
            <n-icon :component="HomeOutline" aria-hidden="true" />
            <span>{{ t('workspace.overview') }}</span>
          </router-link>
          <router-link :class="{ active: section === 'pipelines' }" :to="{ name: 'project-pipelines', params: { name: project.name } }">
            <n-icon :component="GitNetworkOutline" aria-hidden="true" />
            <span>{{ t('workspace.pipelines') }}</span>
          </router-link>
          <router-link :class="{ active: section === 'builds' }" :to="{ name: 'project-builds', params: { name: project.name } }">
            <n-icon :component="BuildOutline" aria-hidden="true" />
            <span>{{ t('workspace.builds') }}</span>
          </router-link>
          <router-link :class="{ active: section === 'settings' }" :to="{ name: 'project-settings', params: { name: project.name } }">
            <n-icon :component="SettingsOutline" aria-hidden="true" />
            <span>{{ t('workspace.settings') }}</span>
          </router-link>
        </nav>
        <button v-if="section !== 'overview'" type="button" class="btn-outline workspace-refresh" data-testid="workspace-refresh" @click="refreshProject">
          <n-icon :component="RefreshOutline" /> {{ t('workspace.refresh') }}
        </button>
      </div>

      <component
        :is="sectionComponent"
        :project="project"
        :refresh-token="refreshToken"
        @project-updated="refreshProject"
      />

      <PipelineCreateDialog
        :show="showCreate"
        :locked-project="project.name"
        focus-selector="[data-testid='workspace-new-pipeline']"
        @update:show="(show: boolean) => { if (!show) closeCreate() }"
      />
    </div>
  </div>
</template>

<style scoped>
.project-workspace-page { width: 100%; }
/* 工作区跟随主内容区铺开；固定 1440px 居中会在宽屏两侧制造大片空白，
   也让项目详情看起来像一张悬浮的窄页面。主壳已经提供统一内边距，
   这里不再额外限宽或居中。 */
.workspace-shell,
.workspace-state { width: 100%; max-width: none; margin-left: 0; margin-right: 0; }
.workspace-state { margin-top: 24px; margin-bottom: 24px; display: grid; gap: 18px; }
.workspace-header { display: flex; align-items: flex-start; justify-content: space-between; gap: 24px; padding: 4px 0 16px; }
.workspace-title-row { display: flex; align-items: center; gap: 10px; min-height: 30px; }
.workspace-title-row .page-title { display: flex; align-items: center; margin: 0; line-height: 30px; }
.scm-badge { display: inline-flex; align-items: center; justify-content: center; gap: 5px; height: 24px; padding: 0 8px; border: 1px solid var(--sisy-color-border); border-radius: 999px; color: var(--sisy-color-text-secondary); background: var(--sisy-color-surface); font-size: 12px; font-weight: 600; line-height: 1; }
.scm-badge .n-icon { color: var(--sisy-color-primary); font-size: 15px; }
.workspace-repository { display: flex; align-items: center; gap: 10px; margin-top: 10px; min-width: 0; }
.workspace-repository-label { flex-shrink: 0; color: var(--sisy-color-text-secondary); font-size: 12px; }
.workspace-repo-link { display: inline-flex; align-items: center; gap: 5px; min-width: 0; color: var(--sisy-color-primary); font-size: 13px; text-decoration: none; }
.workspace-repo-link:hover { text-decoration: underline; }
.workspace-repo-link > .n-icon { flex-shrink: 0; font-size: 14px; }
.workspace-repo-url { overflow-wrap: anywhere; }
.workspace-repo-link--empty { color: var(--sisy-color-text-tertiary); }
.workspace-navigation { display: flex; align-items: stretch; gap: 12px; border-bottom: 1px solid var(--sisy-color-border); margin-bottom: 20px; }
.workspace-tabs { display: flex; flex: 1; min-width: 0; gap: 24px; overflow-x: auto; }
.workspace-tabs a { display: inline-flex; align-items: center; gap: 6px; padding: 10px 2px 12px; color: var(--sisy-color-text-2); text-decoration: none; white-space: nowrap; border-bottom: 2px solid transparent; }
.workspace-tabs a .n-icon { font-size: 15px; }
.workspace-tabs a.active { color: var(--sisy-color-primary); border-bottom-color: var(--sisy-color-primary); font-weight: 600; }
.workspace-refresh { flex-shrink: 0; align-self: center; display: inline-flex; align-items: center; gap: 5px; }
@media (max-width: 767px) {
  .workspace-header { flex-direction: column; }
  .workspace-shell { padding: 0 4px; }
  .workspace-repository { align-items: flex-start; flex-wrap: wrap; gap: 4px 8px; }
  .workspace-repo-link { max-width: 100%; }
}
</style>
