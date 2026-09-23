<script setup lang="ts">
// 轻量应用入口：登录与初始化引导只需要公开页面和消息反馈。
// 认证后的侧栏、顶栏、抽屉以及偏好逻辑放在异步壳中，避免公开页同步
// 下载认证后才会用到的应用代码。

import { computed, defineAsyncComponent } from 'vue'
import { useRoute } from 'vue-router'
import { NConfigProvider, NMessageProvider, zhCN, enUS, dateZhCN, dateEnUS } from 'naive-ui'

import { currentLocale } from '@/i18n'
import { useAuthStore } from '@/stores/auth'
import { useDarkMode } from '@/composables/useDarkMode'

const AppShell = defineAsyncComponent(() => import('./AppShell.vue'))
const route = useRoute()
const auth = useAuthStore()
const {
  theme,
  themeOverrides,
} = useDarkMode()

const locale = computed(() => currentLocale())
const naiveLocale = computed(() => (locale.value === 'zh-CN' ? zhCN : enUS))
const naiveDateLocale = computed(() => (locale.value === 'zh-CN' ? dateZhCN : dateEnUS))
const isBareRoute = computed(() => route.name === 'login' || route.name === 'setup')
const showShell = computed(() => auth.isAuthed && !isBareRoute.value)
</script>

<template>
  <n-config-provider
    :theme="theme"
    :theme-overrides="themeOverrides"
    :locale="naiveLocale"
    :date-locale="naiveDateLocale"
  >
    <n-message-provider>
      <AppShell v-if="showShell" />

      <div v-else class="app-bare">
        <main class="app-main">
          <RouterView />
        </main>
      </div>
    </n-message-provider>
  </n-config-provider>
</template>
