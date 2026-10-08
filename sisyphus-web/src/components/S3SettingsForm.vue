<script setup lang="ts">
import { onMounted, reactive, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { NAlert, NButton } from 'naive-ui'
import { s3ConfigApi } from '@/api/client'
import type { BuildStorageInput, S3ConfigState } from '@/api/types'
import { ApiError } from '@/api/http'
import { describeSubmitError } from '@/api/errors'

const { t } = useI18n()
const state = ref<S3ConfigState>()
const enabled = ref(false)
const backend = ref<'local' | 's3'>('local')
const draft = reactive({ endpoint: '', region: '', bucket: '', prefix: '', ca_path: '', path_style: true, access_key_id: '', secret_access_key: '' })
const textFields = ['endpoint', 'region', 'bucket', 'prefix', 'ca_path'] as const
const busy = ref(false)
const denied = ref(false)
const error = ref('')
const success = ref('')

function accept(value: S3ConfigState) {
  state.value = value
  backend.value = value.saved.build_data_backend
  enabled.value = value.saved.s3 != null
  Object.assign(draft, { endpoint: '', region: '', bucket: '', prefix: '', ca_path: '', path_style: true }, value.saved.s3 ?? {})
  draft.ca_path = value.saved.s3?.ca_path ?? ''
  draft.access_key_id = ''
  draft.secret_access_key = ''
}
function failed(reason: unknown) {
  if (reason instanceof ApiError && reason.code === 'FORBIDDEN') denied.value = true
  else error.value = describeSubmitError(reason)
}
function input(): BuildStorageInput {
  return { build_data_backend: backend.value, s3: enabled.value ? {
    endpoint: draft.endpoint, region: draft.region, bucket: draft.bucket, prefix: draft.prefix, path_style: draft.path_style,
    ca_path: draft.ca_path || null,
    ...(draft.access_key_id ? { access_key_id: draft.access_key_id } : {}),
    ...(draft.secret_access_key ? { secret_access_key: draft.secret_access_key } : {}),
  } : null }
}
async function load() {
  busy.value = true; error.value = ''; success.value = ''
  try { accept(await s3ConfigApi.get()) } catch (reason) { failed(reason) }
  finally { busy.value = false }
}
async function save() {
  busy.value = true; error.value = ''; success.value = ''
  try { accept(await s3ConfigApi.put(input())); success.value = t(state.value?.restart_required ? 'storageSettings.saved' : 'instanceSettings.inSync') }
  catch (reason) { failed(reason) } finally { busy.value = false }
}
async function test() {
  busy.value = true; error.value = ''; success.value = ''
  try { const report = await s3ConfigApi.testConnection(input()); if (report.ok) success.value = t('storageSettings.testOk'); else error.value = t('storageSettings.testFailed') }
  catch (reason) { failed(reason) } finally { busy.value = false }
}
onMounted(() => { void load() })
</script>

<template>
  <section class="sisy-card storage-settings">
    <h2>{{ t('storageSettings.title') }}</h2>
    <p>{{ t('storageSettings.description') }}</p>
    <n-alert v-if="denied" type="warning">{{ t('instanceSettings.adminOnly') }}</n-alert>
    <template v-else>
      <n-alert v-if="error" type="error" role="alert">{{ error }}</n-alert>
      <p v-if="success" role="status">{{ success }}</p>
      <form v-if="state" @submit.prevent="save">
        <n-alert v-if="state.restart_required" type="warning" data-testid="storage-pending">{{ t('instanceSettings.restartRequired') }}</n-alert>
        <div data-testid="storage-effective">
          <p>{{ t('instanceSettings.effective') }}: {{ state.effective.build_data_backend === 's3' ? 'S3' : t('storageSettings.local') }}</p>
          <dl v-if="state.effective.s3">
            <template v-for="field in textFields" :key="field">
              <dt>{{ t(`setup.s3Fields.${field}`) }}</dt>
              <dd>{{ state.effective.s3[field] || '—' }}</dd>
            </template>
            <dt>{{ t('setup.s3Fields.path_style') }}</dt>
            <dd>{{ t(state.effective.s3.path_style ? 'instanceSettings.enabled' : 'instanceSettings.disabled') }}</dd>
            <dt>{{ t('storageSettings.credentials') }}</dt>
            <dd>{{ t(state.effective.s3.credentials_configured ? 'setup.configured' : 'setup.missing') }}</dd>
          </dl>
          <p v-else>S3: {{ t('setup.missing') }}</p>
        </div>
        <fieldset :disabled="busy">
          <legend>{{ t('instanceSettings.savedValue') }}</legend>
          <label>{{ t('setup.buildDataBackend') }}
            <select v-model="backend" name="storage_backend"><option value="local">{{ t('storageSettings.local') }}</option><option value="s3" :disabled="!enabled">S3</option></select>
          </label>
          <label><input v-model="enabled" type="checkbox" name="storage_s3_enabled" @change="!enabled && (backend = 'local')" /> {{ t('setup.s3Enable') }}</label>
          <template v-if="enabled">
            <label v-for="field in textFields" :key="field">{{ t(`setup.s3Fields.${field}`) }}<input v-model="draft[field]" :name="`storage_${field}`" :required="['endpoint', 'region', 'bucket'].includes(field)" /></label>
            <label><input v-model="draft.path_style" type="checkbox" name="storage_path_style" /> {{ t('setup.s3Fields.path_style') }}</label>
            <p data-testid="storage-saved-credentials">{{ t('storageSettings.credentials') }}: {{ t(state.saved.s3?.credentials_configured ? 'setup.configured' : 'setup.missing') }}</p>
            <p>{{ state.saved.s3?.credentials_configured ? t('storageSettings.keepCredentials') : t('storageSettings.requireCredentials') }}</p>
            <label>{{ t('setup.s3Fields.access_key_id') }}<input v-model="draft.access_key_id" type="password" name="storage_access_key_id" autocomplete="new-password" :required="!state.saved.s3?.credentials_configured" /></label>
            <label>{{ t('setup.s3Fields.secret_access_key') }}<input v-model="draft.secret_access_key" type="password" name="storage_secret_access_key" autocomplete="new-password" :required="!state.saved.s3?.credentials_configured" /></label>
          </template>
        </fieldset>
        <footer><n-button attr-type="submit" type="primary" :loading="busy">{{ t('instanceSettings.save') }}</n-button><n-button :disabled="busy || !enabled" @click="test">{{ t('artifacts.testConnection') }}</n-button><n-button :disabled="busy" @click="load">{{ t('instanceSettings.refresh') }}</n-button></footer>
      </form>
      <n-button v-else :loading="busy" @click="load">{{ t('instanceSettings.retry') }}</n-button>
    </template>
  </section>
</template>

<style scoped>
.storage-settings { padding: 24px; margin-top: 16px; }
fieldset { border: 0; padding: 0; display: grid; gap: 14px; margin: 20px 0; }
legend { padding: 0; margin-bottom: 14px; font-weight: 600; }
dl { display: grid; grid-template-columns: auto minmax(0, 1fr); gap: 8px 16px; }
dd { margin: 0; overflow-wrap: anywhere; }
label { display: flex; align-items: center; gap: 12px; flex-wrap: wrap; }
input:not([type="checkbox"]), select { color: var(--sisy-color-text); background: var(--sisy-color-bg); border: 1px solid var(--sisy-color-border); padding: 8px; flex: 1; min-width: 180px; }
footer { display: flex; gap: 12px; flex-wrap: wrap; }
</style>
