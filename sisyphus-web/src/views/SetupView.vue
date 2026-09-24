<script setup lang="ts">
// First-run Setup: deployment token -> short-lived Setup cookie -> first admin.
import { ref } from 'vue'
import { useRouter } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { NAlert, NButton, NForm, NFormItem, NInput } from 'naive-ui'
import AuthCard from '@/components/base/AuthCard.vue'
import { setupApi, type SetupConfig, type SetupPath, type SetupCompleteRequest } from '@/api/client'
import { ApiError } from '@/api/http'
import { describeSubmitError } from '@/api/errors'
import { useAuthStore } from '@/stores/auth'

const { t } = useI18n()
const router = useRouter()
const auth = useAuthStore()
const token = ref('')
const username = ref('admin')
const password = ref('')
const verified = ref(false)
const currentStep = ref<'paths' | 'storage' | 'admin'>('paths')
const setupConfig = ref<SetupConfig | null>(null)
const retentionDays = ref('')
const logRetentionDays = ref('')
const logArchiveBackend = ref('local')
const s3Enabled = ref(false)
const s3TextKeys = ['endpoint', 'region', 'bucket', 'prefix', 'ca_path'] as const
type S3TextKey = typeof s3TextKeys[number]
const s3Values = ref<Record<S3TextKey, string>>({ endpoint: '', region: '', bucket: '', prefix: '', ca_path: '' })
const s3PathStyle = ref(true)
const s3AccessKeyId = ref('')
const s3SecretAccessKey = ref('')
const restartRequired = ref(false)
const pathKeys = ['data_dir', 'local_artifacts', 'master_key_path'] as const
const submitting = ref(false)
const errorMessage = ref('')

function onS3Toggle(): void {
  if (!setupConfig.value?.s3.configured && setupConfig.value?.log_archive_backend.editable) {
    logArchiveBackend.value = s3Enabled.value ? 's3' : 'local'
  }
}

async function verifyToken(): Promise<void> {
  errorMessage.value = ''
  submitting.value = true
  try {
    await setupApi.verify(token.value.trim())
    token.value = ''
    setupConfig.value = await setupApi.config()
    retentionDays.value = String(setupConfig.value.retention_days.value)
    logRetentionDays.value = String(setupConfig.value.log_retention_days.value)
    logArchiveBackend.value = setupConfig.value.log_archive_backend.value
    s3Enabled.value = setupConfig.value.s3.configured
    for (const key of s3TextKeys) s3Values.value[key] = setupConfig.value.s3[key].value
    s3PathStyle.value = setupConfig.value.s3.path_style.value
    currentStep.value = 'paths'
    verified.value = true
  } catch (err) {
    if (err instanceof ApiError && err.status === 404) {
      auth.dismissSetupFlow()
      await router.replace({ name: 'login' })
      return
    }
    errorMessage.value = describeSubmitError(err)
  } finally {
    submitting.value = false
  }
}

function sourceLabel(path: Pick<SetupPath, 'source'>): string {
  return t(`setup.sources.${path.source}`)
}

function displayPath(path: string): string {
  return path.replaceAll('\\', '/')
}

function resetOptionalSettings(): void {
  const config = setupConfig.value
  if (!config) return
  retentionDays.value = String(config.retention_days.value)
  logRetentionDays.value = String(config.log_retention_days.value)
  logArchiveBackend.value = config.log_archive_backend.value
  s3Enabled.value = config.s3.configured
  for (const key of s3TextKeys) s3Values.value[key] = config.s3[key].value
  s3PathStyle.value = config.s3.path_style.value
  s3AccessKeyId.value = ''
  s3SecretAccessKey.value = ''
}

function goToStep(step: 'paths' | 'storage' | 'admin'): void {
  errorMessage.value = ''
  currentStep.value = step
}

function skipOptionalSettings(): void {
  resetOptionalSettings()
  goToStep('admin')
}

function continueFromStorage(): void {
  const config = setupConfig.value
  if ((config?.retention_days.editable && (!Number.isInteger(Number(retentionDays.value)) || Number(retentionDays.value) < 1)) ||
      (config?.log_retention_days.editable && (!Number.isInteger(Number(logRetentionDays.value)) || Number(logRetentionDays.value) < 1))) {
    errorMessage.value = t('setup.retentionInvalid')
    return
  }
  goToStep('admin')
}

async function completeSetup(): Promise<void> {
  errorMessage.value = ''
  const retentionValue = setupConfig.value?.retention_days.editable ? Number(retentionDays.value) : undefined
  const logRetentionValue = setupConfig.value?.log_retention_days.editable ? Number(logRetentionDays.value) : undefined
  const invalidRetention =
    (retentionValue != null && (!Number.isInteger(retentionValue) || retentionValue < 1)) ||
    (logRetentionValue != null && (!Number.isInteger(logRetentionValue) || logRetentionValue < 1))
  if (invalidRetention) {
    errorMessage.value = t('setup.retentionInvalid')
    return
  }
  const retention = retentionValue != null && retentionValue !== setupConfig.value?.retention_days.value ? retentionValue : undefined
  const logRetention = logRetentionValue != null && logRetentionValue !== setupConfig.value?.log_retention_days.value ? logRetentionValue : undefined
  const request: SetupCompleteRequest = {
    username: username.value.trim(),
    password: password.value,
    ...(retention != null ? { retention_days: retention } : {}),
    ...(logRetention != null ? { log_retention_days: logRetention } : {}),
  }
  const config = setupConfig.value
  if (config?.log_archive_backend.editable && (logArchiveBackend.value !== config.log_archive_backend.value || (s3Enabled.value && !config.s3.configured))) {
    request.log_archive_backend = logArchiveBackend.value
  }
  if (config && s3Enabled.value) {
    const s3: NonNullable<SetupCompleteRequest['s3']> = {}
    for (const key of s3TextKeys) {
      if (config.s3[key].editable && s3Values.value[key] !== config.s3[key].value) s3[key] = s3Values.value[key]
    }
    if (config.s3.path_style.editable && s3PathStyle.value !== config.s3.path_style.value) s3.path_style = s3PathStyle.value
    if (config.s3.access_key_id.editable && s3AccessKeyId.value) s3.access_key_id = s3AccessKeyId.value
    if (config.s3.secret_access_key.editable && s3SecretAccessKey.value) s3.secret_access_key = s3SecretAccessKey.value
    if (Object.keys(s3).length || !config.s3.configured) request.s3 = s3
  }
  submitting.value = true
  try {
    const result = await setupApi.complete(request)
    password.value = ''
    s3AccessKeyId.value = ''
    s3SecretAccessKey.value = ''
    auth.dismissSetupFlow()
    if (result.restart_required) restartRequired.value = true
    else await router.replace({ name: 'login' })
  } catch (err) {
    if (err instanceof ApiError && err.status === 404) {
      auth.dismissSetupFlow()
      await router.replace({ name: 'login' })
      return
    }
    if (err instanceof ApiError && err.status === 401) {
      verified.value = false
      currentStep.value = 'paths'
      errorMessage.value = t('setup.authorizationExpired')
      return
    }
    errorMessage.value = describeSubmitError(err)
  } finally {
    submitting.value = false
  }
}
</script>

<template>
  <div class="auth-page setup-page" :class="{ 'setup-page-wide': verified && !restartRequired }">
    <AuthCard class="setup-card">
      <n-alert v-if="errorMessage" type="error" :title="errorMessage" role="alert" class="setup-alert" />

      <section v-if="restartRequired" class="setup-step">
        <h2 class="setup-step-title">{{ t('setup.restartTitle') }}</h2>
        <p class="setup-desc">{{ t('setup.restartDesc') }}</p>
        <n-button type="primary" @click="router.replace({ name: 'login' })">{{ t('auth.login') }}</n-button>
      </section>

      <section v-else-if="!verified" class="setup-step">
        <p class="setup-desc setup-token-desc">{{ t('setup.tokenDesc') }}</p>
        <n-form label-placement="top" class="setup-form">
          <n-form-item :show-label="false">
            <n-input
              v-model:value="token"
              type="text"
              :input-props="{ name: 'setup-token', autocomplete: 'off' }"
              @keyup.enter="verifyToken"
            />
          </n-form-item>
        </n-form>
        <n-button type="primary" :disabled="submitting || !token.trim()" :loading="submitting" @click="verifyToken">
          {{ submitting ? t('setup.submitting') : t('setup.verifyToken') }}
        </n-button>
      </section>

      <template v-else>
        <section v-if="currentStep === 'paths' && setupConfig" class="setup-step">
          <div class="setup-storage setup-storage-paths">
            <div class="setup-storage-heading">
              <h2 class="setup-step-title">{{ t('setup.storageTitle') }}</h2>
              <p class="setup-desc">{{ t('setup.storageDesc') }}</p>
            </div>
            <dl class="setup-paths">
              <div v-for="key in pathKeys" :key="key" class="setup-path-card">
                <div class="setup-path-card-heading">
                  <dt>{{ t(`setup.paths.${key}`) }}</dt>
                  <span class="setup-path-source">{{ sourceLabel(setupConfig[key]) }} · {{ t('setup.readOnly') }}</span>
                </div>
                <dd>
                  <code>{{ displayPath(setupConfig[key].value) }}</code>
                </dd>
              </div>
            </dl>
            <p class="setup-path-help">{{ t('setup.changePaths') }}</p>
          </div>
          <div class="setup-actions setup-path-actions">
            <n-button type="primary" @click="goToStep('storage')">{{ t('setup.next') }}</n-button>
          </div>
        </section>

        <section v-else-if="currentStep === 'storage' && setupConfig" class="setup-step">
          <div class="setup-storage-heading setup-config-heading">
            <h2 class="setup-step-title">{{ t('setup.optionalTitle') }}</h2>
            <p class="setup-desc">{{ t('setup.optionalDesc') }}</p>
          </div>
          <div class="setup-config-layout">
          <section class="setup-config-card setup-backend-card">
            <div class="setup-config-card-heading">
              <div>
                <span class="setup-config-eyebrow">S3</span>
                <h3 class="setup-subtitle">{{ t('setup.s3Title') }}</h3>
              </div>
              <label class="setup-toggle"><input v-model="s3Enabled" type="checkbox" name="setup-s3-enabled" :disabled="setupConfig.s3.configured" @change="onS3Toggle" /> <span>{{ t('setup.s3Enable') }}</span></label>
            </div>
            <p class="setup-desc setup-card-desc">{{ t('setup.s3Desc') }}</p>
            <template v-if="s3Enabled">
              <n-form label-placement="top" class="setup-form setup-s3-form">
                <n-form-item v-for="key in s3TextKeys" :key="key" :label="t(`setup.s3Fields.${key}`)">
                  <n-input v-model:value="s3Values[key]" :disabled="!setupConfig.s3[key].editable" :input-props="{ name: `setup-s3-${key}` }" />
                  <span class="setup-field-hint">{{ sourceLabel(setupConfig.s3[key]) }} · {{ setupConfig.s3[key].editable ? t('setup.editable') : t('setup.readOnly') }}</span>
                </n-form-item>
                <n-form-item :label="t('setup.s3Fields.access_key_id')">
                  <n-input v-model:value="s3AccessKeyId" type="password" :disabled="!setupConfig.s3.access_key_id.editable" :input-props="{ name: 'setup-s3-access-key-id', autocomplete: 'off' }" />
                  <span class="setup-field-hint">{{ setupConfig.s3.access_key_id.configured ? t('setup.configured') : t('setup.missing') }} · {{ sourceLabel(setupConfig.s3.access_key_id) }} · {{ setupConfig.s3.access_key_id.editable ? t('setup.editable') : t('setup.readOnly') }}</span>
                </n-form-item>
                <n-form-item :label="t('setup.s3Fields.secret_access_key')">
                  <n-input v-model:value="s3SecretAccessKey" type="password" :disabled="!setupConfig.s3.secret_access_key.editable" :input-props="{ name: 'setup-s3-secret-access-key', autocomplete: 'off' }" />
                  <span class="setup-field-hint">{{ setupConfig.s3.secret_access_key.configured ? t('setup.configured') : t('setup.missing') }} · {{ sourceLabel(setupConfig.s3.secret_access_key) }} · {{ setupConfig.s3.secret_access_key.editable ? t('setup.editable') : t('setup.readOnly') }}</span>
                </n-form-item>
              </n-form>
              <label><input v-model="s3PathStyle" type="checkbox" name="setup-s3-path-style" :disabled="!setupConfig.s3.path_style.editable" /> {{ t('setup.s3Fields.path_style') }}</label>
              <span class="setup-field-hint">{{ sourceLabel(setupConfig.s3.path_style) }} · {{ setupConfig.s3.path_style.editable ? t('setup.editable') : t('setup.readOnly') }}</span>
            </template>
            <label for="setup-log-backend">{{ t('setup.logBackend') }}</label>
            <select id="setup-log-backend" v-model="logArchiveBackend" name="setup-log-backend" :disabled="!setupConfig.log_archive_backend.editable">
              <option value="local">local</option>
              <option value="s3" :disabled="!s3Enabled">S3</option>
            </select>
            <span class="setup-field-hint">
              {{ setupConfig.log_archive_backend.value === 's3' ? 'S3' : 'local' }} {{ t('setup.activeValue') }} ·
              {{ sourceLabel(setupConfig.log_archive_backend) }} ·
              {{ setupConfig.log_archive_backend.editable ? t('setup.editable') : t('setup.readOnly') }}
            </span>
          </section>
          <section class="setup-config-card setup-retention-card">
            <div class="setup-config-card-heading">
              <div>
                <span class="setup-config-eyebrow">RETENTION</span>
                <h3 class="setup-subtitle">{{ t('setup.retentionTitle') }}</h3>
              </div>
            </div>
            <p class="setup-desc setup-card-desc">{{ t('setup.retentionDesc') }}</p>
            <n-form label-placement="top" class="setup-form setup-retention-form">
              <n-form-item :label="t('setup.retentionDays')">
                <n-input
                  v-model:value="retentionDays"
                  type="text"
                  :disabled="!setupConfig.retention_days.editable"
                  :input-props="{ name: 'setup-retention-days', min: 1, inputmode: 'numeric' }"
                />
                <span class="setup-field-hint">
                  {{ setupConfig.retention_days.value }} {{ t('setup.activeValue') }} ·
                  {{ sourceLabel(setupConfig.retention_days) }} ·
                  {{ setupConfig.retention_days.editable ? t('setup.editable') : t('setup.readOnly') }}
                </span>
              </n-form-item>
              <n-form-item :label="t('setup.logRetentionDays')">
                <n-input
                  v-model:value="logRetentionDays"
                  type="text"
                  :disabled="!setupConfig.log_retention_days.editable"
                  :input-props="{ name: 'setup-log-retention-days', min: 1, inputmode: 'numeric' }"
                />
                <span class="setup-field-hint">
                  {{ setupConfig.log_retention_days.value }} {{ t('setup.activeValue') }} ·
                  {{ sourceLabel(setupConfig.log_retention_days) }} ·
                  {{ setupConfig.log_retention_days.editable ? t('setup.editable') : t('setup.readOnly') }}
                </span>
              </n-form-item>
            </n-form>
            <p v-if="setupConfig.restart_required" class="setup-desc">
              {{ t('setup.retentionRestart') }}
            </p>
          </section>
        </div>
        <div class="setup-actions">
          <n-button @click="goToStep('paths')">{{ t('setup.back') }}</n-button>
          <n-button @click="skipOptionalSettings">{{ t('setup.skip') }}</n-button>
          <n-button type="primary" @click="continueFromStorage">{{ t('setup.next') }}</n-button>
        </div>
      </section>

      <section v-else class="setup-step">
        <h2 class="setup-step-title">{{ t('setup.step1Title') }}</h2>
        <p class="setup-desc">{{ t('setup.step1Desc') }}</p>
        <n-form label-placement="top" class="setup-form">
          <n-form-item :label="t('auth.username')">
            <n-input v-model:value="username" :input-props="{ name: 'admin-username', autocomplete: 'username' }" />
          </n-form-item>
          <n-form-item :label="t('auth.password')">
            <n-input v-model:value="password" type="password" :input-props="{ name: 'admin-password', autocomplete: 'new-password' }" />
          </n-form-item>
        </n-form>
        <div class="setup-actions">
          <n-button @click="goToStep('storage')">{{ t('setup.back') }}</n-button>
          <n-button type="primary" :disabled="submitting || !username.trim() || password.length < 8" :loading="submitting" @click="completeSetup">
            {{ submitting ? t('setup.submitting') : t('setup.createAdmin') }}
          </n-button>
        </div>
      </section>
      </template>
    </AuthCard>
  </div>
</template>

<style scoped>
.setup-page {
  margin: auto;
  width: 100%;
  max-width: 600px;
  padding: 24px 16px;
}
.setup-page-wide {
  max-width: 680px;
}
.setup-desc {
  margin: 0 0 16px;
  color: var(--sisy-color-text-secondary);
  font-size: 13px;
  line-height: 1.6;
}
.setup-token-desc {
  color: var(--sisy-color-text);
  font-weight: 500;
}
.setup-step {
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.setup-step-title {
  margin: 0;
  font-size: 15px;
  font-weight: 600;
}
.setup-alert {
  margin-bottom: 16px;
}
.setup-form {
  margin: 0;
}
.setup-storage {
  display: grid;
  gap: 8px;
}
.setup-storage-paths {
  gap: 0;
}
.setup-storage-heading {
  margin-bottom: 22px;
}
.setup-storage-heading .setup-step-title {
  margin-bottom: 8px;
  color: var(--sisy-color-text);
  font-size: 24px;
  font-weight: 700;
  letter-spacing: -0.02em;
  line-height: 1.25;
}
.setup-storage-heading .setup-desc {
  max-width: 52ch;
  margin: 0;
  font-size: 13px;
}
.setup-config-heading {
  margin-bottom: 4px;
}
.setup-config-heading .setup-step-title {
  font-size: 22px;
}
.setup-config-layout {
  display: grid;
  grid-template-columns: 1fr;
  gap: 12px;
  align-items: start;
}
.setup-config-card {
  min-width: 0;
  padding: 16px;
  border: 1px solid var(--sisy-color-border);
  border-radius: var(--sisy-radius);
  background: var(--sisy-color-surface);
}
.setup-config-card-heading {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
  min-height: 42px;
}
.setup-config-eyebrow {
  display: block;
  margin-bottom: 5px;
  color: var(--sisy-color-primary);
  font-size: 10px;
  font-weight: 700;
  letter-spacing: 0.12em;
}
.setup-config-card .setup-subtitle {
  font-size: 15px;
}
.setup-card-desc {
  margin: 12px 0 16px;
  font-size: 12px;
  line-height: 1.55;
}
.setup-toggle {
  display: inline-flex;
  align-items: center;
  flex: 0 0 auto;
  gap: 6px;
  color: var(--sisy-color-text);
  font-size: 12px;
  line-height: 1.4;
  text-align: right;
}
.setup-toggle input {
  accent-color: var(--sisy-color-primary);
}
.setup-s3-form,
.setup-retention-form {
  margin: 0;
}
.setup-config-card :deep(.n-form-item-blank) {
  display: block;
}
.setup-config-card .setup-field-hint {
  font-size: 11px;
}
.setup-config-card > label:not(.setup-toggle) {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  margin-top: 4px;
  font-size: 12px;
}
.setup-config-card > select {
  width: 100%;
  min-height: 34px;
  margin-top: 6px;
  padding: 0 9px;
  border: 1px solid var(--sisy-color-border);
  border-radius: var(--sisy-radius-small);
  background: var(--sisy-color-surface);
  color: var(--sisy-color-text);
}
.setup-retention-card {
  background: linear-gradient(180deg, var(--sisy-color-surface), var(--sisy-color-bg));
}
.setup-retention-card > .setup-desc:last-child {
  margin: 14px 0 0;
  padding-top: 12px;
  border-top: 1px solid var(--sisy-color-border);
  font-size: 11px;
}
.setup-actions {
  display: flex;
  flex-wrap: wrap;
  justify-content: flex-end;
  gap: 8px;
}
.setup-path-actions {
  margin-top: 4px;
  padding-top: 16px;
  border-top: 1px solid var(--sisy-color-border);
}
.setup-retention {
  display: grid;
  gap: 8px;
  margin-top: 8px;
  padding-top: 12px;
  border-top: 1px solid var(--sisy-color-border);
}
.setup-subtitle {
  margin: 0;
  font-size: 14px;
}
.setup-field-hint {
  display: block;
  margin-top: 4px;
  color: var(--sisy-color-text-secondary);
  font-size: 12px;
}
.setup-paths {
  display: grid;
  gap: 10px;
  margin: 0;
}
.setup-path-card {
  min-width: 0;
  padding: 14px 16px;
  border: 1px solid var(--sisy-color-border);
  border-radius: var(--sisy-radius);
  background: var(--sisy-color-surface);
}
.setup-path-card-heading {
  display: flex;
  align-items: center;
  min-width: 0;
  gap: 8px;
}
.setup-paths dt {
  flex: 1;
  color: var(--sisy-color-text);
  font-size: 13px;
  font-weight: 600;
}
.setup-path-source {
  font-size: 12px;
  color: var(--sisy-color-text-secondary);
}
.setup-paths dd {
  margin: 10px 0 0;
}
.setup-paths code {
  display: block;
  padding: 9px 11px;
  border: 1px solid var(--sisy-color-border);
  border-radius: var(--sisy-radius-small);
  background: var(--sisy-color-surface);
  color: var(--sisy-color-text);
  font-size: 13px;
  line-height: 1.5;
  overflow-wrap: anywhere;
}
.setup-path-help {
  margin: 18px 0 2px;
  padding: 12px 14px;
  border-left: 3px solid var(--sisy-color-primary);
  border-radius: 0 var(--sisy-radius-small) var(--sisy-radius-small) 0;
  background: var(--sisy-color-primary-soft);
  color: var(--sisy-color-text-secondary);
  font-size: 12px;
  line-height: 1.65;
}
@media (max-width: 560px) {
  .setup-path-card-heading {
    flex-wrap: wrap;
  }
  .setup-path-source {
    width: 100%;
  }
  .setup-path-card {
    padding: 12px;
  }
  .setup-storage-heading .setup-step-title {
    font-size: 21px;
  }
}
</style>
