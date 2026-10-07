<script setup lang="ts">
import { onMounted, reactive, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { NAlert, NButton, NSkeleton } from 'naive-ui'
import { instanceSettingsApi } from '@/api/client'
import type { InstanceSettings, InstanceSettingsResponse } from '@/api/types'
import { ApiError } from '@/api/http'
import { describeSubmitError } from '@/api/errors'
import SmtpSettingsForm from '@/components/SmtpSettingsForm.vue'

const { t } = useI18n()
const state = ref<InstanceSettingsResponse>()
const draft = reactive<InstanceSettings>({ registration_enabled: false, metrics_auth: true })
const fields: (keyof InstanceSettings)[] = ['registration_enabled', 'metrics_auth']
const loading = ref(false)
const saving = ref(false)
const adminOnly = ref(false)
const error = ref('')
const savedMessage = ref(false)

function accept(value: InstanceSettingsResponse) {
  state.value = value
  Object.assign(draft, value.saved)
}

function failed(reason: unknown) {
  if (reason instanceof ApiError && reason.code === 'FORBIDDEN') adminOnly.value = true
  else error.value = describeSubmitError(reason)
}

async function load() {
  loading.value = true
  error.value = ''
  savedMessage.value = false
  try { accept(await instanceSettingsApi.get()) } catch (reason) { failed(reason) }
  finally { loading.value = false }
}

async function save() {
  saving.value = true
  error.value = ''
  savedMessage.value = false
  try { accept(await instanceSettingsApi.put({ ...draft })); savedMessage.value = true }
  catch (reason) { failed(reason) }
  finally { saving.value = false }
}

onMounted(() => { void load() })
</script>

<template>
  <main class="instance-settings">
    <header><h1>{{ t('instanceSettings.title') }}</h1><p>{{ t('instanceSettings.description') }}</p></header>
    <n-alert v-if="adminOnly" type="warning" role="alert">{{ t('instanceSettings.adminOnly') }}</n-alert>
    <template v-else>
      <n-alert v-if="error" type="error" role="alert">{{ error }} <n-button v-if="!state" @click="load">{{ t('instanceSettings.retry') }}</n-button></n-alert>
      <n-skeleton v-if="loading && !state" height="180px" />
      <form v-if="state" class="sisy-card" @submit.prevent="save">
        <n-alert v-if="state.restart_required" type="warning" data-testid="restart-required" role="status">{{ t('instanceSettings.restartRequired') }}</n-alert>
        <n-alert v-else type="info" role="status">{{ t('instanceSettings.inSync') }}</n-alert>
        <p v-if="savedMessage" role="status">{{ t('instanceSettings.saved') }}</p>
        <div class="settings-table">
          <table>
            <thead><tr><th>{{ t('instanceSettings.setting') }}</th><th>{{ t('instanceSettings.effective') }}</th><th>{{ t('instanceSettings.savedValue') }}</th><th>{{ t('instanceSettings.status') }}</th></tr></thead>
            <tbody>
              <tr v-for="field in fields" :key="field">
                <th scope="row"><label :for="field">{{ t(`instanceSettings.${field}`) }}</label><p>{{ t(`instanceSettings.${field}Help`) }}</p></th>
                <td :data-testid="`effective-${field}`">{{ t(state.effective[field] ? 'instanceSettings.enabled' : 'instanceSettings.disabled') }}</td>
                <td><input :id="field" v-model="draft[field]" :name="field" type="checkbox" :disabled="saving || loading" /> {{ t(state.saved[field] ? 'instanceSettings.enabled' : 'instanceSettings.disabled') }}</td>
                <td><span v-if="state.pending_restart.includes(field)" data-testid="setting-pending">{{ t('instanceSettings.pending') }}</span><span v-else>{{ t('instanceSettings.applied') }}</span></td>
              </tr>
            </tbody>
          </table>
        </div>
        <footer><n-button attr-type="submit" type="primary" :loading="saving" :disabled="loading">{{ t('instanceSettings.save') }}</n-button><n-button :disabled="saving || loading" @click="load">{{ t('instanceSettings.refresh') }}</n-button></footer>
      </form>
      <SmtpSettingsForm v-if="state" />
    </template>
  </main>
</template>

<style scoped>
.instance-settings { padding: 28px; max-width: 1100px; margin: auto; }
header { margin-bottom: 24px; }
h1 { font-size: 24px; margin: 0 0 10px; }
header p, th p { color: var(--sisy-color-text-secondary); }
.sisy-card { padding: 24px; margin-top: 16px; }
.settings-table { overflow-x: auto; margin: 20px 0; }
table { width: 100%; text-align: left; border-collapse: collapse; }
th, td { padding: 16px 12px; border-bottom: 1px solid var(--sisy-color-border); }
th p { font-weight: normal; font-size: 13px; max-width: 400px; }
input { accent-color: var(--sisy-color-primary); }
footer { display: flex; gap: 12px; }
@media (max-width: 768px) { .instance-settings, .sisy-card { padding: 16px; } }
</style>
