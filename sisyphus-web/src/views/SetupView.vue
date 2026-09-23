<script setup lang="ts">
// First-run Setup: deployment token -> short-lived Setup cookie -> first admin.
import { ref } from 'vue'
import { useRouter } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { NAlert, NButton, NForm, NFormItem, NInput } from 'naive-ui'
import AuthCard from '@/components/base/AuthCard.vue'
import { setupApi, type SetupConfig, type SetupPath, type SetupRetention } from '@/api/client'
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
const pathKeys = ['data_dir', 'local_artifacts', 'master_key_path'] as const
const submitting = ref(false)
const errorMessage = ref('')

async function verifyToken(): Promise<void> {
  errorMessage.value = ''
  submitting.value = true
  try {
    await setupApi.verify(token.value.trim())
    token.value = ''
    setupConfig.value = await setupApi.config()
    retentionDays.value = String(setupConfig.value.retention_days.value)
    logRetentionDays.value = String(setupConfig.value.log_retention_days.value)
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

function sourceLabel(path: SetupPath | SetupRetention): string {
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
  submitting.value = true
  try {
    await setupApi.complete({
      username: username.value.trim(),
      password: password.value,
      ...(retention != null ? { retention_days: retention } : {}),
      ...(logRetention != null ? { log_retention_days: logRetention } : {}),
    })
    password.value = ''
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

      <section v-if="!verified" class="setup-step">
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
