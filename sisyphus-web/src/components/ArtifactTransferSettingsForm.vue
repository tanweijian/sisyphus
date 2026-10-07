<script setup lang="ts">
import { onMounted, reactive, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { NAlert, NButton, NSkeleton } from 'naive-ui'
import { artifactTransferSettingsApi } from '@/api/client'
import type { ArtifactTransferLimits, ArtifactTransferSettingsResponse } from '@/api/types'
import { describeSubmitError } from '@/api/errors'
import { artifactTransferFields, artifactTransferValidationIssues, defaultArtifactTransferLimits } from '@/utils/artifactTransferSettings'

const { t } = useI18n()
const state = ref<ArtifactTransferSettingsResponse>()
const draft = reactive<ArtifactTransferLimits>({ ...defaultArtifactTransferLimits })
const loading = ref(false)
const saving = ref(false)
const error = ref('')
const savedMessage = ref(false)

function accept(value: ArtifactTransferSettingsResponse) {
  state.value = value
  Object.assign(draft, value.saved)
}

async function load() {
  loading.value = true
  error.value = ''
  savedMessage.value = false
  try { accept(await artifactTransferSettingsApi.get()) }
  catch (reason) { error.value = describeSubmitError(reason) }
  finally { loading.value = false }
}

async function save() {
  error.value = ''
  savedMessage.value = false
  const issues = artifactTransferValidationIssues(draft)
  if (issues.length) {
    error.value = t(`artifactTransferSettings.${issues[0]!.message}`)
    return
  }
  saving.value = true
  try { accept(await artifactTransferSettingsApi.put({ ...draft })); savedMessage.value = true }
  catch (reason) { error.value = describeSubmitError(reason) }
  finally { saving.value = false }
}

onMounted(() => { void load() })
</script>

<template>
  <section class="sisy-card" data-testid="artifact-transfer-settings">
    <h2>{{ t('artifactTransferSettings.title') }}</h2>
    <p>{{ t('artifactTransferSettings.description') }}</p>
    <n-alert v-if="error" type="error" role="alert">{{ error }} <n-button v-if="!state" @click="load">{{ t('instanceSettings.retry') }}</n-button></n-alert>
    <n-skeleton v-if="loading && !state" height="180px" />
    <form v-if="state" @submit.prevent="save">
      <n-alert v-if="state.restart_required" type="warning" data-testid="artifact-restart-required" role="status">{{ t('instanceSettings.restartRequired') }}</n-alert>
      <n-alert v-else type="info" role="status">{{ t('instanceSettings.inSync') }}</n-alert>
      <p v-if="savedMessage" role="status">{{ t('instanceSettings.saved') }}</p>
      <div class="settings-table">
        <table>
          <thead><tr><th>{{ t('instanceSettings.setting') }}</th><th>{{ t('instanceSettings.effective') }}</th><th>{{ t('instanceSettings.savedValue') }}</th><th>{{ t('instanceSettings.status') }}</th></tr></thead>
          <tbody>
            <tr v-for="{ field, min, max } in artifactTransferFields" :key="field">
              <th scope="row"><label :for="`artifact-${field}`">{{ t(`artifactTransferSettings.${field}`) }}</label><p>{{ t(`artifactTransferSettings.${field}Help`) }}</p></th>
              <td :data-testid="`artifact-effective-${field}`">{{ state.effective[field] }} {{ t('artifactTransferSettings.bytes') }}</td>
              <td><input :id="`artifact-${field}`" v-model.number="draft[field]" :name="field" type="number" :min="min" :max="max" step="1" required :disabled="saving || loading" /><p>{{ t('artifactTransferSettings.savedBytes', { value: state.saved[field] }) }}</p></td>
              <td><span v-if="state.pending_restart.includes(field)" data-testid="artifact-pending">{{ t('instanceSettings.pending') }}</span><span v-else>{{ t('instanceSettings.applied') }}</span></td>
            </tr>
          </tbody>
        </table>
      </div>
      <footer><n-button attr-type="submit" type="primary" :loading="saving" :disabled="loading">{{ t('artifactTransferSettings.save') }}</n-button><n-button data-testid="artifact-refresh" :disabled="saving || loading" @click="load">{{ t('instanceSettings.refresh') }}</n-button></footer>
    </form>
  </section>
</template>

<style scoped>
.sisy-card { padding: 24px; margin-top: 16px; }
.settings-table { overflow-x: auto; margin: 20px 0; }
table { width: 100%; text-align: left; border-collapse: collapse; }
th, td { padding: 16px 12px; border-bottom: 1px solid var(--sisy-color-border); }
p { color: var(--sisy-color-text-secondary); }
th p { font-weight: normal; font-size: 13px; max-width: 400px; }
input { width: 180px; padding: 8px; color: var(--sisy-color-text); background: var(--sisy-color-bg); border: 1px solid var(--sisy-color-border); border-radius: 4px; }
footer { display: flex; gap: 12px; }
@media (max-width: 768px) { .sisy-card { padding: 16px; } }
</style>
