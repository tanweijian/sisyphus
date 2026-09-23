import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia, type Pinia } from 'pinia'
import { createMemoryHistory, createRouter, type Router } from 'vue-router'

import App from '@/App.vue'
import { i18n, setLocale } from '@/i18n'
import { useAuthStore } from '@/stores/auth'

describe('App 入口（认证应用壳异步加载）', () => {
  let pinia: Pinia
  let router: Router
  let wrapper: VueWrapper

  beforeEach(async () => {
    setLocale('zh-CN')
    pinia = createPinia()
    setActivePinia(pinia)
    router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/login', name: 'login', component: { template: '<div data-testid="login-page" />' } },
        { path: '/setup', name: 'setup', component: { template: '<div data-testid="setup-page" />' } },
        { path: '/', name: 'overview', component: { template: '<div data-testid="overview-page" />' } },
      ],
    })
    await router.push('/login')
    await router.isReady()
  })

  afterEach(() => {
    wrapper?.unmount()
    vi.restoreAllMocks()
  })

  it('未认证访问登录页时不加载认证应用壳模块', async () => {
    wrapper = mount(App, {
      global: { plugins: [pinia, router, i18n] },
    })

    expect(wrapper.find('[data-testid="shell-loading"]').exists()).toBe(true)

    await vi.waitFor(() => {
      expect(wrapper.find('[data-testid="login-page"]').exists()).toBe(true)
    }, { timeout: 5000 })

    expect(wrapper.find('.app-sidebar').exists()).toBe(false)
  })

  it('初始化引导页保持无侧栏布局且不加载认证应用壳模块', async () => {
    await router.replace('/setup')
    wrapper = mount(App, {
      global: { plugins: [pinia, router, i18n] },
    })

    await vi.waitFor(() => {
      expect(wrapper.find('[data-testid="setup-page"]').exists()).toBe(true)
    }, { timeout: 5000 })

    expect(wrapper.find('.app-sidebar').exists()).toBe(false)
  })

  it('认证应用壳加载期间保留桌面侧栏与顶栏结构', async () => {
    await router.replace('/')
    useAuthStore().setAuthed({ username: 'alice', isAdmin: false })
    wrapper = mount(App, {
      global: { plugins: [pinia, router, i18n] },
    })

    expect(wrapper.find('[data-testid="shell-loading"]').exists()).toBe(true)
    expect(wrapper.find('.app-sidebar').exists()).toBe(true)
    expect(wrapper.find('.app-topbar').exists()).toBe(true)

    await vi.waitFor(() => {
      expect(wrapper.find('[data-testid="overview-page"]').exists()).toBe(true)
    }, { timeout: 5000 })
  })

})
