<script setup lang="ts">
import { onMounted, reactive, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { NAlert, NButton } from 'naive-ui'
import { smtpConfigApi } from '@/api/client'
import type { SmtpConfigRequest, SmtpConfigState } from '@/api/types'
import { ApiError } from '@/api/http'
import { describeSubmitError } from '@/api/errors'

const { t } = useI18n()
const state = ref<SmtpConfigState>()
const draft = reactive<SmtpConfigRequest>({ host: '', port: 587, username: '', tls: 'starttls', from_address: '' })
const password = ref('')
const clearPassword = ref(false)
const loading = ref(false)
const saving = ref(false)
const adminOnly = ref(false)
const error = ref('')
const savedMessage = ref(false)

function accept(value: SmtpConfigState) {
  state.value = value
  if (value.config) {
    const { host, port, username, tls, from_address } = value.config
    Object.assign(draft, { host, port, username, tls, from_address })
  }
  password.value = ''
  clearPassword.value = false
}
function failed(reason: unknown) {
  if (reason instanceof ApiError && reason.code === 'FORBIDDEN') adminOnly.value = true
  else error.value = describeSubmitError(reason)
}
async function load() {
  loading.value = true
  error.value = ''
  savedMessage.value = false
  try { accept(await smtpConfigApi.get()) } catch (reason) { failed(reason) }
  finally { loading.value = false }
}
async function save() {
  saving.value = true
  error.value = ''
  savedMessage.value = false
  const input: SmtpConfigRequest = { ...draft }
  if (clearPassword.value) input.password = ''
  else if (password.value !== '') input.password = password.value
  try { accept(await smtpConfigApi.put(input)); savedMessage.value = true }
  catch (reason) { failed(reason) }
  finally { saving.value = false }
}
onMounted(() => { void load() })
</script>

<template>
  <section class="sisy-card smtp-settings">
    <h2>{{ t('smtpSettings.title') }}</h2>
    <p>{{ t('smtpSettings.description') }}</p>
    <n-alert v-if="adminOnly" type="warning" role="alert">{{ t('instanceSettings.adminOnly') }}</n-alert>
    <template v-else>
      <n-alert v-if="error" type="error" role="alert">{{ error }}</n-alert>
      <form v-if="state" data-testid="smtp-settings" @submit.prevent="save">
        <p role="status">{{ t(state.configured ? 'smtpSettings.configured' : 'smtpSettings.unconfigured') }} · {{ t(state.config?.password_set ? 'smtpSettings.passwordSet' : 'smtpSettings.passwordUnset') }}</p>
        <p v-if="savedMessage" role="status">{{ t('smtpSettings.saved') }}</p>
        <fieldset :disabled="loading || saving">
          <label for="smtp_host">{{ t('smtpSettings.host') }}<input id="smtp_host" v-model="draft.host" name="smtp_host" required /></label>
          <label for="smtp_port">{{ t('smtpSettings.port') }}<input id="smtp_port" v-model.number="draft.port" name="smtp_port" type="number" min="1" max="65535" required /></label>
          <label for="smtp_tls">{{ t('smtpSettings.tls') }}<select id="smtp_tls" v-model="draft.tls" name="smtp_tls"><option value="none">{{ t('smtpSettings.tlsNone') }}</option><option value="starttls">STARTTLS</option><option value="implicit">{{ t('smtpSettings.tlsImplicit') }}</option></select></label>
          <label for="smtp_from_address">{{ t('smtpSettings.fromAddress') }}<input id="smtp_from_address" v-model="draft.from_address" name="smtp_from_address" required /></label>
          <label for="smtp_username">{{ t('smtpSettings.username') }}<input id="smtp_username" v-model="draft.username" name="smtp_username" autocomplete="off" /></label>
          <label for="smtp_password">{{ t('smtpSettings.password') }}<input id="smtp_password" v-model="password" name="smtp_password" type="password" autocomplete="new-password" :disabled="clearPassword" /></label>
          <p>{{ t('smtpSettings.passwordHelp') }}</p>
          <label class="clear-password"><input v-model="clearPassword" name="smtp_clear_password" type="checkbox" />{{ t('smtpSettings.clearPassword') }}</label>
        </fieldset>
        <footer><n-button attr-type="submit" type="primary" :loading="saving" :disabled="loading">{{ t('instanceSettings.save') }}</n-button><n-button :disabled="saving || loading" @click="load">{{ t('instanceSettings.refresh') }}</n-button></footer>
      </form>
      <n-button v-else :loading="loading" @click="load">{{ t('instanceSettings.retry') }}</n-button>
    </template>
  </section>
</template>

<style scoped>
.smtp-settings { padding: 24px; margin-top: 24px; }
h2 { margin: 0; font-size: 20px; }
p { color: var(--sisy-color-text-secondary); }
fieldset { border: 0; padding: 0; display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 16px; margin: 20px 0; }
label { display: flex; flex-direction: column; gap: 8px; }
input, select { color: var(--sisy-color-text); background: var(--sisy-color-bg); border: 1px solid var(--sisy-color-border); border-radius: 6px; padding: 8px; }
.clear-password { flex-direction: row; align-items: center; }
footer { display: flex; gap: 12px; }
@media (max-width: 768px) { fieldset { grid-template-columns: 1fr; } .smtp-settings { padding: 16px; } }
</style>
