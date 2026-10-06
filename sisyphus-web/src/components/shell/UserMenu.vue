<script setup lang="ts">
import { computed, h } from 'vue'
import { useI18n } from 'vue-i18n'
import { NDropdown, NIcon } from 'naive-ui'
import type { DropdownOption } from 'naive-ui'
import {
  CheckmarkOutline,
  CloudUpload,
  DocumentText,
  Language,
  LockClosed,
  LogOutOutline,
  MoonOutline,
  People,
  SettingsOutline,
  SunnyOutline,
} from '@vicons/ionicons5'

import { currentLocale } from '@/i18n'
import { useDarkMode } from '@/composables/useDarkMode'
import { buildUserMenuOptions } from '@/utils/userMenu'
import UserCardButton from './UserCardButton.vue'

const props = withDefaults(defineProps<{
  show: boolean
  isAdmin: boolean
  username: string
  avatarChar: string
  variant?: 'sidebar' | 'icon'
}>(), {
  variant: 'sidebar',
})

const emit = defineEmits<{
  'update:show': [show: boolean]
  select: [key: string]
}>()

const { t } = useI18n()
const { preference: themePreference } = useDarkMode()
const locale = computed(() => currentLocale())

function renderDropdownIcon(icon: ReturnType<typeof import('vue').defineComponent>) {
  return () => h(NIcon, { component: icon })
}

const iconByKey: Record<string, ReturnType<typeof import('vue').defineComponent>> = {
  secrets: LockClosed,
  audit: DocumentText,
  upgrade: CloudUpload,
  users: People,
  settings: SettingsOutline,
  language: Language,
  sun: SunnyOutline,
  moon: MoonOutline,
  logout: LogOutOutline,
  check: CheckmarkOutline,
}

const options = computed<DropdownOption[]>(() =>
  buildUserMenuOptions(
    {
      isAdmin: props.isAdmin,
      locale: locale.value,
      themePreference: themePreference.value,
      labels: {
        adminSecrets: t('routes.adminSecrets'),
        adminAudit: t('routes.adminAudit'),
        adminUpgrade: t('routes.adminUpgrade'),
        adminUsers: t('routes.adminUsers'),
        adminSettings: t('routes.adminSettings'),
        language: t('app.langLabel'),
        theme: t('app.themeLabel'),
        themeSystem: t('app.themeSystem'),
        themeLight: t('app.themeLight'),
        themeDark: t('app.themeDark'),
        logout: t('auth.logout'),
      },
    },
    (key) => {
      const icon = iconByKey[key]
      return icon == null ? undefined : renderDropdownIcon(icon)
    },
  ),
)

function handleSelect(key: string | number): void {
  emit('select', String(key))
}
</script>

<template>
  <n-dropdown
    trigger="click"
    :show="show"
    :options="options"
    @update:show="emit('update:show', $event)"
    @select="handleSelect"
  >
    <UserCardButton
      v-if="variant === 'sidebar'"
      :is-admin="isAdmin"
      :username="username"
      :avatar-char="avatarChar"
    />
    <button
      v-else
      type="button"
      class="user-logout"
      data-testid="drawer-prefs"
      :aria-label="t('app.prefsMenu')"
    >
      <n-icon :component="SettingsOutline" />
    </button>
  </n-dropdown>
</template>
