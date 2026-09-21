<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { NAlert, NButton, NIcon, NSkeleton } from 'naive-ui'
import { OpenOutline, RefreshOutline } from '@vicons/ionicons5'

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

async function loadProject(): Promise<void> {
  loading.value = true
  error.value = ''
  notFound.value = false
  try {
    project.value = await projectsApi.get(projectName.value)
  } catch (err) {
    project.value = null
    if (err instanceof ApiError && err.status === 404) notFound.value = true
    else error.value = describeSubmitError(err)
  } finally {
    loading.value = false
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

const sectionTitle = computed(() => {
  const key = section.value === 'overview' ? 'workspace.overview' : `workspace.${section.value}`
  return t(key)
})

onMounted(() => void loadProject())
watch(projectName, (name, previousName) => {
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
            <span class="badge neutral">{{ project.scm_type === 'none' ? t('projects.scmNone') : project.scm_type }}</span>
          </div>
          <a
            v-if="project.scm_url"
            class="workspace-repo-link"
            :href="project.scm_url"
            target="_blank"
            rel="noreferrer"
            data-testid="workspace-repo-link"
          >
            {{ project.scm_url }}
            <n-icon :component="OpenOutline" />
          </a>
          <span v-else class="workspace-repo-link workspace-repo-link--empty">{{ t('projects.scmNone') }}</span>
        </div>
        <n-button
          v-if="project.effective_role === 'admin'"
          type="primary"
          data-testid="workspace-new-pipeline"
          @click="router.replace({ query: { ...route.query, create: '1' } })"
        >
          {{ t('workspace.newPipeline') }}
        </n-button>
      </header>

      <nav class="workspace-tabs" :aria-label="t('workspace.sections')" data-testid="workspace-tabs">
        <router-link :class="{ active: section === 'overview' }" :to="{ name: 'project-detail', params: { name: project.name } }">{{ t('workspace.overview') }}</router-link>
        <router-link :class="{ active: section === 'pipelines' }" :to="{ name: 'project-pipelines', params: { name: project.name } }">{{ t('workspace.pipelines') }}</router-link>
        <router-link :class="{ active: section === 'builds' }" :to="{ name: 'project-builds', params: { name: project.name } }">{{ t('workspace.builds') }}</router-link>
        <router-link :class="{ active: section === 'settings' }" :to="{ name: 'project-settings', params: { name: project.name } }">{{ t('workspace.settings') }}</router-link>
      </nav>

      <div class="workspace-section-heading">
        <h2>{{ sectionTitle }}</h2>
        <button type="button" class="btn-outline" data-testid="workspace-refresh" @click="refreshProject">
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
.workspace-shell { width: min(100%, 1440px); margin: 0 auto; }
.workspace-state { width: min(100%, 900px); margin: 24px auto; display: grid; gap: 18px; }
.workspace-header { display: flex; align-items: flex-start; justify-content: space-between; gap: 24px; padding: 4px 0 16px; }
.workspace-title-row { display: flex; align-items: center; gap: 10px; }
.workspace-repo-link { display: inline-flex; align-items: center; gap: 5px; margin-top: 8px; color: var(--sisy-color-primary); font-size: 13px; word-break: break-all; }
.workspace-repo-link--empty { color: var(--sisy-color-text-3); }
.workspace-tabs { display: flex; gap: 24px; border-bottom: 1px solid var(--sisy-color-border); margin-bottom: 20px; overflow-x: auto; }
.workspace-tabs a { padding: 10px 2px 12px; color: var(--sisy-color-text-2); text-decoration: none; white-space: nowrap; border-bottom: 2px solid transparent; }
.workspace-tabs a.active { color: var(--sisy-color-primary); border-bottom-color: var(--sisy-color-primary); font-weight: 600; }
.workspace-section-heading { display: flex; align-items: center; justify-content: space-between; gap: 12px; margin-bottom: 14px; }
.workspace-section-heading h2 { margin: 0; font-size: 20px; }
.workspace-section-heading .btn-outline { display: inline-flex; align-items: center; gap: 5px; }
@media (max-width: 767px) { .workspace-header { flex-direction: column; } .workspace-shell { padding: 0 4px; } }
</style>
