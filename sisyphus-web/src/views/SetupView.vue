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
  <div class="auth-page setup-page">
    <AuthCard class="setup-card">
      <p class="setup-intro">{{ t('setup.intro') }}</p>
      <n-alert v-if="errorMessage" type="error" :title="errorMessage" role="alert" class="setup-alert" />

      <section v-if="restartRequired" class="setup-step">
        <h2 class="setup-step-title">{{ t('setup.restartTitle') }}</h2>
        <p class="setup-desc">{{ t('setup.restartDesc') }}</p>
        <n-button type="primary" @click="router.replace({ name: 'login' })">{{ t('auth.login') }}</n-button>
      </section>

      <section v-else-if="!verified" class="setup-step">
        <h2 class="setup-step-title">{{ t('setup.tokenTitle') }}</h2>
        <p class="setup-desc">{{ t('setup.tokenDesc') }}</p>
        <n-form label-placement="top" class="setup-form">
          <n-form-item :label="t('setup.tokenLabel')">
            <n-input
              v-model:value="token"
              type="password"
              :input-props="{ name: 'setup-token', autocomplete: 'off' }"
              @keyup.enter="verifyToken"
            />
          </n-form-item>
        </n-form>
        <n-button type="primary" :disabled="submitting || !token.trim()" :loading="submitting" @click="verifyToken">
          {{ submitting ? t('setup.submitting') : t('setup.verifyToken') }}
        </n-button>
      </section>

      <section v-else class="setup-step">
        <div v-if="setupConfig" class="setup-storage">
          <h2 class="setup-step-title">{{ t('setup.storageTitle') }}</h2>
          <p class="setup-desc">{{ t('setup.storageDesc') }}</p>
          <dl class="setup-paths">
            <div v-for="key in pathKeys" :key="key">
              <dt>{{ t(`setup.paths.${key}`) }}</dt>
              <dd>
                <code>{{ setupConfig[key].value }}</code>
                <span>{{ sourceLabel(setupConfig[key]) }} · {{ t('setup.readOnly') }}</span>
              </dd>
            </div>
          </dl>
          <p class="setup-desc">{{ t('setup.changePaths') }}</p>
          <div class="setup-retention">
            <h3 class="setup-subtitle">{{ t('setup.s3Title') }}</h3>
            <p class="setup-desc">{{ t('setup.s3Desc') }}</p>
            <label><input v-model="s3Enabled" type="checkbox" name="setup-s3-enabled" :disabled="setupConfig.s3.configured" @change="onS3Toggle" /> {{ t('setup.s3Enable') }}</label>
            <template v-if="s3Enabled">
              <n-form label-placement="top" class="setup-form">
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
          </div>
          <div class="setup-retention">
            <h3 class="setup-subtitle">{{ t('setup.retentionTitle') }}</h3>
            <p class="setup-desc">{{ t('setup.retentionDesc') }}</p>
            <n-form label-placement="top" class="setup-form">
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
          </div>
        </div>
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
        <n-button type="primary" :disabled="submitting || !username.trim() || password.length < 8" :loading="submitting" @click="completeSetup">
          {{ submitting ? t('setup.submitting') : t('setup.createAdmin') }}
        </n-button>
      </section>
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
.setup-intro,
.setup-desc {
  margin: 0 0 16px;
  color: var(--sisy-color-text-secondary);
  font-size: 13px;
  line-height: 1.6;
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
.setup-paths > div {
  min-width: 0;
}
.setup-paths dt {
  font-size: 12px;
  color: var(--sisy-color-text-secondary);
}
.setup-paths dd {
  display: flex;
  flex-wrap: wrap;
  justify-content: space-between;
  gap: 4px 12px;
  margin: 2px 0 0;
  font-size: 12px;
}
.setup-paths code {
  overflow-wrap: anywhere;
}
.setup-paths span {
  color: var(--sisy-color-text-secondary);
}
</style>
