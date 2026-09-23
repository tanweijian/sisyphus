<script setup lang="ts">
// 轻量应用入口：只按认证态选择异步壳。公开页与认证页各自持有
// Naive UI provider，避免入口同步下载组件库、主题和日期 locale。

import { defineAsyncComponent, defineComponent, h } from 'vue'
import type { AsyncComponentLoader, Component } from 'vue'
import { useRoute } from 'vue-router'

import { currentLocale } from '@/i18n'
import { useAuthStore } from '@/stores/auth'

function localizedText(zhCN: string, enUS: string): string {
  return currentLocale() === 'zh-CN' ? zhCN : enUS
}

function loadingContent() {
  return [
    h('span', { class: 'shell-load-spinner', 'aria-hidden': 'true' }),
    h('span', localizedText('正在加载页面…', 'Loading page…')),
  ]
}

function errorContent() {
  return [
    h('strong', localizedText('页面加载失败', 'Failed to load page')),
    h(
      'button',
      {
        type: 'button',
        onClick: () => window.location.reload(),
      },
      localizedText('重试', 'Retry'),
    ),
  ]
}

const PublicShellLoading = defineComponent({
  name: 'PublicShellLoading',
  setup: () => () =>
    h('div', { class: 'app-bare' }, [
      h('main', { class: 'app-main' }, [
        h(
          'div',
          {
            class: 'shell-load-state',
            role: 'status',
            'aria-live': 'polite',
            'data-testid': 'shell-loading',
          },
          loadingContent(),
        ),
      ]),
    ]),
})

const PublicShellLoadError = defineComponent({
  name: 'PublicShellLoadError',
  setup: () => () =>
    h('div', { class: 'app-bare' }, [
      h('main', { class: 'app-main' }, [
        h(
          'div',
          {
            class: 'shell-load-state shell-load-error',
            role: 'alert',
            'data-testid': 'shell-load-error',
          },
          errorContent(),
        ),
      ]),
    ]),
})

function authenticatedShellState(
  kind: 'loading' | 'error',
  content: ReturnType<typeof h>[],
) {
  return h('div', { class: 'app-shell shell-load-layout' }, [
    h('aside', {
      class: 'app-sidebar shell-load-sidebar',
      'aria-hidden': 'true',
    }),
    h('div', { class: 'app-body' }, [
      h('header', {
        class: 'app-topbar shell-load-topbar',
        'aria-hidden': 'true',
      }),
      h('main', { class: 'app-main' }, [
        h(
          'div',
          {
            class: ['shell-load-state', kind === 'error' && 'shell-load-error'],
            role: kind === 'loading' ? 'status' : 'alert',
            'aria-live': kind === 'loading' ? 'polite' : undefined,
            'data-testid': `shell-${kind}`,
          },
          content,
        ),
      ]),
    ]),
  ])
}

const AppShellLoading = defineComponent({
  name: 'AppShellLoading',
  setup: () => () => authenticatedShellState('loading', loadingContent()),
})

const AppShellLoadError = defineComponent({
  name: 'AppShellLoadError',
  setup: () => () => authenticatedShellState('error', errorContent()),
})

function asyncShell(
  loader: AsyncComponentLoader,
  loadingComponent: Component,
  errorComponent: Component,
) {
  return defineAsyncComponent({
    loader,
    loadingComponent,
    errorComponent,
    delay: 0,
    timeout: 15_000,
    onError(_error, retry, fail, attempts) {
      if (attempts < 3) retry()
      else fail()
    },
  })
}

const AppShell = asyncShell(
  () => import('./AppShell.vue'),
  AppShellLoading,
  AppShellLoadError,
)
const PublicShell = asyncShell(
  () => import('./PublicShell.vue'),
  PublicShellLoading,
  PublicShellLoadError,
)
const route = useRoute()
const auth = useAuthStore()
</script>

<template>
  <AppShell v-if="auth.isAuthed && route.name !== 'login' && route.name !== 'setup'" />
  <PublicShell v-else />
</template>

<style>
.shell-load-state {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 12px;
  min-height: calc(100vh - 48px);
  color: var(--sisy-color-text-secondary);
  font-size: 14px;
}

.shell-load-layout {
  min-height: 100vh;
}

.shell-load-sidebar {
  width: 316px;
  flex: 0 0 316px;
  background: var(--sisy-color-sidebar);
}

.shell-load-topbar {
  min-height: 60px;
}

.shell-load-spinner {
  width: 20px;
  height: 20px;
  border: 2px solid var(--sisy-color-border);
  border-top-color: var(--sisy-color-primary);
  border-radius: 50%;
  animation: shell-load-spin 0.8s linear infinite;
}

.shell-load-error {
  flex-direction: column;
  color: var(--sisy-color-text);
}

.shell-load-error button {
  border: 1px solid var(--sisy-color-border);
  border-radius: var(--sisy-radius);
  padding: 7px 14px;
  background: var(--sisy-color-surface);
  color: var(--sisy-color-text);
  font: inherit;
  cursor: pointer;
}

@keyframes shell-load-spin {
  to {
    transform: rotate(360deg);
  }
}

@media (prefers-reduced-motion: reduce) {
  .shell-load-spinner {
    animation: none;
  }
}

@media (max-width: 767px) {
  .shell-load-sidebar {
    display: none;
  }
}
</style>
