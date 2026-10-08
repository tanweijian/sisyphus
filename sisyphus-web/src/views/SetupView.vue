<script setup lang="ts">
// First-run Setup: deployment token -> short-lived Setup cookie -> first admin.
import { validRetentionDays } from '@/api/runtimePolicy'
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
const currentStep = ref<'database' | 'storage' | 'admin'>('database')
const setupConfig = ref<SetupConfig | null>(null)
const retentionDays = ref('')
const logRetentionDays = ref('')
const buildDataBackend = ref('local')
const databaseBackend = ref<'sqlite' | 'postgresql'>('sqlite')
const postgresHost = ref('')
const postgresPort = ref('5432')
const postgresDatabase = ref('')
const postgresUsername = ref('')
const postgresPassword = ref('')
const postgresTls = ref<'verify-full' | 'disable'>('verify-full')
const postgresCaPath = ref('')
const s3Enabled = ref(false)
const s3TextKeys = ['endpoint', 'region', 'bucket', 'prefix', 'ca_path'] as const
type S3TextKey = typeof s3TextKeys[number]
const s3Values = ref<Record<S3TextKey, string>>({ endpoint: '', region: '', bucket: '', prefix: '', ca_path: '' })
const s3PathStyle = ref(true)
const s3AccessKeyId = ref('')
const s3SecretAccessKey = ref('')
const submitting = ref(false)
const errorMessage = ref('')

function onS3Toggle(): void {
  if (!s3Enabled.value) buildDataBackend.value = 'local'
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
    buildDataBackend.value = setupConfig.value.build_data_backend.value
    const database = setupConfig.value.database
    databaseBackend.value = database?.backend.value === 'postgresql' ? 'postgresql' : 'sqlite'
    postgresHost.value = database?.postgres.host.value ?? ''
    postgresPort.value = String(database?.postgres.port.value ?? 5432)
    postgresDatabase.value = database?.postgres.database.value ?? ''
    postgresUsername.value = database?.postgres.username.value ?? ''
    postgresPassword.value = ''
    postgresTls.value = database?.postgres.tls.value ?? 'verify-full'
    postgresCaPath.value = database?.postgres.ca_path.value ?? ''
    s3Enabled.value = setupConfig.value.s3.configured
    for (const key of s3TextKeys) s3Values.value[key] = setupConfig.value.s3[key].value
    s3PathStyle.value = setupConfig.value.s3.path_style.value
    currentStep.value = setupConfig.value.state === 'database_ready' ? 'storage' : 'database'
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

function readOnlyHint(path: Pick<SetupPath, 'source'>): string {
  return path.source === 'default'
    ? t('setup.fieldLocked')
    : t('setup.fieldLockedBySource', { source: t(`setup.sources.${path.source}`) })
}

function resetOptionalSettings(): void {
  const config = setupConfig.value
  if (!config) return
  retentionDays.value = String(config.retention_days.value)
  logRetentionDays.value = String(config.log_retention_days.value)
  buildDataBackend.value = config.build_data_backend.value
  s3Enabled.value = config.s3.configured
  for (const key of s3TextKeys) s3Values.value[key] = config.s3[key].value
  s3PathStyle.value = config.s3.path_style.value
  s3AccessKeyId.value = ''
  s3SecretAccessKey.value = ''
}

function goToStep(step: 'database' | 'storage' | 'admin'): void {
  errorMessage.value = ''
  currentStep.value = step
}

function skipOptionalSettings(): void {
  resetOptionalSettings()
  continueFromStorage()
}

async function initializeDatabase(): Promise<void> {
  errorMessage.value = ''
  submitting.value = true
  const config = setupConfig.value
  try {
    const postgres: NonNullable<SetupCompleteRequest['postgres']> = {}
    if (databaseBackend.value === 'postgresql' && config?.database) {
      const fields = config.database.postgres
      if (fields.host.editable) postgres.host = postgresHost.value.trim()
      if (fields.port.editable) postgres.port = Number(postgresPort.value)
      if (fields.database.editable) postgres.database = postgresDatabase.value.trim()
      if (fields.username.editable) postgres.username = postgresUsername.value.trim()
      if (fields.password.editable && postgresPassword.value) postgres.password = postgresPassword.value
      if (fields.tls.editable) postgres.tls = postgresTls.value
      if (fields.ca_path.editable) postgres.ca_path = postgresCaPath.value.trim()
    }
    setupConfig.value = await setupApi.initializeDatabase({ database_backend: databaseBackend.value,
      ...(databaseBackend.value === 'postgresql' ? { postgres } : {}) })
    postgresPassword.value = ''
    goToStep('storage')
  } catch (error) {
    postgresPassword.value = ''
    if (error instanceof ApiError && error.status === 404) {
      auth.dismissSetupFlow()
      await router.replace({ name: 'login' })
      return
    }
    if (error instanceof ApiError && error.status === 401) {
      verified.value = false
      currentStep.value = 'database'
      errorMessage.value = t('setup.authorizationExpired')
    } else errorMessage.value = describeSubmitError(error)
  } finally { submitting.value = false }
}

function continueFromStorage(): void {
  const config = setupConfig.value
  if ((config?.retention_days.editable && !validRetentionDays(Number(retentionDays.value))) ||
      (config?.log_retention_days.editable && !validRetentionDays(Number(logRetentionDays.value)))) {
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
    (retentionValue != null && !validRetentionDays(retentionValue)) ||
    (logRetentionValue != null && !validRetentionDays(logRetentionValue))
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
  if (config?.build_data_backend.editable && (buildDataBackend.value !== config.build_data_backend.value || (s3Enabled.value && !config.s3.configured))) {
    request.build_data_backend = buildDataBackend.value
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
    await setupApi.complete(request)
    password.value = ''
    s3AccessKeyId.value = ''
    s3SecretAccessKey.value = ''
    auth.dismissSetupFlow()
    await router.replace({ name: 'login' })
  } catch (err) {
    if (err instanceof ApiError && err.status === 404) {
      auth.dismissSetupFlow()
      await router.replace({ name: 'login' })
      return
    }
    if (err instanceof ApiError && err.status === 401) {
      verified.value = false
      currentStep.value = 'database'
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
  <div class="auth-page setup-page" :class="{ 'setup-page-wide': verified }">
    <AuthCard class="setup-card">
      <n-alert v-if="errorMessage" type="error" :title="errorMessage" role="alert" class="setup-alert" />

      <section v-if="!verified" class="setup-step">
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
        <section v-if="currentStep === 'database' && setupConfig" class="setup-step">
          <section v-if="setupConfig.database" class="setup-config-card setup-database-card">
            <h2 class="setup-step-title">{{ t('setup.databaseTitle') }}</h2>
            <p class="setup-desc">{{ t('setup.databaseDesc') }}</p>
            <label for="setup-database-backend">{{ t('setup.databaseBackend') }}</label>
            <select id="setup-database-backend" v-model="databaseBackend" :disabled="!setupConfig.database.backend.editable">
              <option value="sqlite">{{ t('setup.databaseSqliteOption') }}</option>
              <option value="postgresql">{{ t('setup.databasePostgresOption') }}</option>
            </select>
            <span v-if="!setupConfig.database.backend.editable" class="setup-field-hint">{{ readOnlyHint(setupConfig.database.backend) }}</span>
            <p class="setup-desc setup-database-help">{{ databaseBackend === 'sqlite' ? t('setup.databaseSqliteDesc') : t('setup.databasePostgresDesc') }}</p>
            <n-form v-if="databaseBackend === 'postgresql'" label-placement="top" class="setup-form setup-postgres-form">
              <n-form-item :label="t('setup.postgresFields.host')">
                <n-input v-model:value="postgresHost" :disabled="!setupConfig.database.postgres.host.editable" :input-props="{ name: 'setup-postgres-host' }" />
                <span v-if="!setupConfig.database.postgres.host.editable" class="setup-field-hint">{{ readOnlyHint(setupConfig.database.postgres.host) }}</span>
              </n-form-item>
              <n-form-item :label="t('setup.postgresFields.port')">
                <n-input v-model:value="postgresPort" :disabled="!setupConfig.database.postgres.port.editable" :input-props="{ name: 'setup-postgres-port', inputmode: 'numeric' }" />
                <span v-if="!setupConfig.database.postgres.port.editable" class="setup-field-hint">{{ readOnlyHint(setupConfig.database.postgres.port) }}</span>
              </n-form-item>
              <n-form-item :label="t('setup.postgresFields.database')">
                <n-input v-model:value="postgresDatabase" :placeholder="t('setup.postgresDatabasePlaceholder')" :disabled="!setupConfig.database.postgres.database.editable" :input-props="{ name: 'setup-postgres-database' }" />
                <span v-if="!setupConfig.database.postgres.database.editable" class="setup-field-hint">{{ readOnlyHint(setupConfig.database.postgres.database) }}</span>
              </n-form-item>
              <n-form-item :label="t('setup.postgresFields.username')">
                <n-input v-model:value="postgresUsername" :disabled="!setupConfig.database.postgres.username.editable" :input-props="{ name: 'setup-postgres-username' }" />
                <span v-if="!setupConfig.database.postgres.username.editable" class="setup-field-hint">{{ readOnlyHint(setupConfig.database.postgres.username) }}</span>
              </n-form-item>
              <n-form-item :label="t('setup.postgresFields.password')">
                <n-input v-model:value="postgresPassword" type="password" :disabled="!setupConfig.database.postgres.password.editable" :input-props="{ name: 'setup-postgres-password', autocomplete: 'new-password' }" />
                <span v-if="setupConfig.database.postgres.password.configured" class="setup-field-hint">{{ t('setup.configured') }}</span>
                <span v-if="!setupConfig.database.postgres.password.editable" class="setup-field-hint">{{ readOnlyHint(setupConfig.database.postgres.password) }}</span>
              </n-form-item>
              <n-form-item :label="t('setup.postgresFields.ca_path')">
                <n-input v-model:value="postgresCaPath" :disabled="!setupConfig.database.postgres.ca_path.editable" :input-props="{ name: 'setup-postgres-ca_path' }" />
                <span v-if="!setupConfig.database.postgres.ca_path.editable" class="setup-field-hint">{{ readOnlyHint(setupConfig.database.postgres.ca_path) }}</span>
              </n-form-item>
              <n-form-item :label="t('setup.postgresFields.tls')">
                <select v-model="postgresTls" :disabled="!setupConfig.database.postgres.tls.editable">
                  <option value="verify-full">{{ t('setup.postgresVerifyTls') }}</option>
                  <option value="disable">{{ t('setup.postgresDisableTls') }}</option>
                </select>
                <span v-if="!setupConfig.database.postgres.tls.editable" class="setup-field-hint">{{ readOnlyHint(setupConfig.database.postgres.tls) }}</span>
              </n-form-item>
            </n-form>
          </section>
          <p class="setup-desc setup-database-continue">{{ t('setup.databaseContinueDesc') }}</p>
          <n-button type="primary" :disabled="submitting" :loading="submitting" @click="initializeDatabase">{{ t('setup.initializeDatabase') }}</n-button>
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
                  <span v-if="!setupConfig.s3[key].editable" class="setup-field-hint">{{ readOnlyHint(setupConfig.s3[key]) }}</span>
                </n-form-item>
                <n-form-item :label="t('setup.s3Fields.access_key_id')">
                  <n-input v-model:value="s3AccessKeyId" type="password" :disabled="!setupConfig.s3.access_key_id.editable" :input-props="{ name: 'setup-s3-access-key-id', autocomplete: 'off' }" />
                  <span v-if="setupConfig.s3.access_key_id.configured" class="setup-field-hint">{{ t('setup.configured') }}</span>
                  <span v-if="!setupConfig.s3.access_key_id.editable" class="setup-field-hint">{{ readOnlyHint(setupConfig.s3.access_key_id) }}</span>
                </n-form-item>
                <n-form-item :label="t('setup.s3Fields.secret_access_key')">
                  <n-input v-model:value="s3SecretAccessKey" type="password" :disabled="!setupConfig.s3.secret_access_key.editable" :input-props="{ name: 'setup-s3-secret-access-key', autocomplete: 'off' }" />
                  <span v-if="setupConfig.s3.secret_access_key.configured" class="setup-field-hint">{{ t('setup.configured') }}</span>
                  <span v-if="!setupConfig.s3.secret_access_key.editable" class="setup-field-hint">{{ readOnlyHint(setupConfig.s3.secret_access_key) }}</span>
                </n-form-item>
              </n-form>
              <label><input v-model="s3PathStyle" type="checkbox" name="setup-s3-path-style" :disabled="!setupConfig.s3.path_style.editable" /> {{ t('setup.s3Fields.path_style') }}</label>
              <span v-if="!setupConfig.s3.path_style.editable" class="setup-field-hint">{{ readOnlyHint(setupConfig.s3.path_style) }}</span>
            </template>
            <label for="setup-build-data-backend">{{ t('setup.buildDataBackend') }}</label>
            <select id="setup-build-data-backend" v-model="buildDataBackend" name="setup-build-data-backend" :disabled="!setupConfig.build_data_backend.editable">
              <option value="local">local</option>
              <option value="s3" :disabled="!s3Enabled">S3</option>
            </select>
            <span v-if="!setupConfig.build_data_backend.editable" class="setup-field-hint">{{ readOnlyHint(setupConfig.build_data_backend) }}</span>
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
                <span v-if="!setupConfig.retention_days.editable" class="setup-field-hint">{{ readOnlyHint(setupConfig.retention_days) }}</span>
              </n-form-item>
              <n-form-item :label="t('setup.logRetentionDays')">
                <n-input
                  v-model:value="logRetentionDays"
                  type="text"
                  :disabled="!setupConfig.log_retention_days.editable"
                  :input-props="{ name: 'setup-log-retention-days', min: 1, inputmode: 'numeric' }"
                />
                <span v-if="!setupConfig.log_retention_days.editable" class="setup-field-hint">{{ readOnlyHint(setupConfig.log_retention_days) }}</span>
              </n-form-item>
            </n-form>
          </section>
        </div>
        <div class="setup-actions">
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
.setup-database-help {
  margin: 16px 0 0;
}
.setup-database-help + .setup-postgres-form {
  margin-top: 16px;
}
.setup-database-continue {
  margin: 0;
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
