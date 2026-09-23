<script setup lang="ts">
import { computed } from 'vue'
import { NConfigProvider, NMessageProvider, dateEnUS, dateZhCN, enUS, zhCN } from 'naive-ui'

import { currentLocale } from '@/i18n'
import { useDarkMode } from '@/composables/useDarkMode'

const {
  theme,
  themeOverrides,
} = useDarkMode()

const naiveLocales = computed(() =>
  currentLocale() === 'zh-CN'
    ? [zhCN, dateZhCN] as const
    : [enUS, dateEnUS] as const,
)
</script>

<template>
  <n-config-provider
    :theme="theme"
    :theme-overrides="themeOverrides"
    :locale="naiveLocales[0]"
    :date-locale="naiveLocales[1]"
  >
    <n-message-provider>
      <div class="app-bare">
        <main class="app-main">
          <RouterView />
        </main>
      </div>
    </n-message-provider>
  </n-config-provider>
</template>
