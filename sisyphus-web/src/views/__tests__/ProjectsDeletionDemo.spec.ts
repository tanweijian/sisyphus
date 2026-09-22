// 项目清理状态 demo（票 #139）：组件使用真实 api client + MSW node server，
// 不替换 global fetch，验证外部发起的清理任务可在页面查看状态。

import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia, type Pinia } from 'pinia'
import { createMemoryHistory, createRouter, type Router } from 'vue-router'
import { NMessageProvider } from 'naive-ui'
import { defineComponent, h } from 'vue'

import { i18n, setLocale } from '@/i18n'
import { server } from '@/mocks/node'
import { useAuthStore } from '@/stores/auth'
import ProjectsView from '@/views/ProjectsView.vue'

const PROJECT_NAME = 'page-delete-demo'

describe('ProjectsView 项目清理状态 demo（票 #139）', () => {
  let pinia: Pinia
  let router: Router
  let wrapper: VueWrapper | null
  let deletionListResponses: number

  const Host = defineComponent({
    name: 'ProjectsDeletionDemoHost',
    setup() {
      return () => h(NMessageProvider, () => h(ProjectsView))
    },
  })

  beforeAll(() => {
    server.listen({ onUnhandledRequest: 'error' })
  })

  beforeEach(async () => {
    setLocale('zh-CN')
    pinia = createPinia()
    setActivePinia(pinia)
    useAuthStore().setAuthed({ username: 'admin', isAdmin: true })
    router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/projects', name: 'projects', component: { template: '<div />' } },
        { path: '/projects/:name', name: 'project-detail', component: { template: '<div />' } },
      ],
    })
    await router.push('/projects')
    await router.isReady()
    const created = await fetch('/api/v1/projects', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        name: PROJECT_NAME,
        scm_type: 'none',
        scm_url: '',
        default_branch: null,
      }),
    })
    expect(created.status).toBe(201)
    deletionListResponses = 0
    server.events.on('response:mocked', ({ request }) => {
      if (request.method === 'GET' && new URL(request.url).pathname === '/api/v1/project-deletions') {
        deletionListResponses += 1
      }
    })
    wrapper = null
  })

  afterEach(() => {
    wrapper?.unmount()
    wrapper = null
    document.body.innerHTML = ''
    server.resetHandlers()
    server.events.removeAllListeners()
    vi.restoreAllMocks()
  })

  afterAll(() => {
    server.close()
  })

  it('清理任务作为项目卡片展示，并在完成后移除', async () => {
    wrapper = mount(Host, {
      attachTo: document.body,
      global: { plugins: [pinia, router, i18n] },
    })
    await vi.waitFor(() => expect(wrapper?.text()).toContain(PROJECT_NAME))
    expect(wrapper.find(`[data-testid="delete-project-${PROJECT_NAME}"]`).exists()).toBe(false)
    await vi.waitFor(() => expect(deletionListResponses).toBe(1))
    await vi.waitFor(() => expect(wrapper?.get('[data-testid="project-cleanup-card-900"]').text()).toContain('排队中'))
    expect(wrapper.get('[data-testid="project-cleanup-card-901"]').text()).toContain('删除中')
    expect(wrapper.get('[data-testid="project-cleanup-card-902"]').text()).toContain('失败')
    expect(wrapper.get('[data-testid="project-cleanup-card-902"]').text()).toContain('对象存储删除失败')
    for (const id of [900, 901, 902]) {
      const card = wrapper.get(`[data-testid="project-cleanup-card-${id}"]`)
      expect(card.attributes('aria-disabled')).toBe('true')
      expect(card.find('[data-testid="project-cleanup-frozen"]').text()).toContain('项目已冻结')
    }
    expect(wrapper.find('[data-testid="project-cleanup-card-903"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="project-deletions"]').exists()).toBe(false)

    const deleted = await fetch(`/api/v1/projects/${PROJECT_NAME}`, { method: 'DELETE' })
    expect(deleted.status).toBe(202)
    const deletion = () => wrapper?.findAll('[data-testid^="project-cleanup-card-"]')
      .find((item) => item.text().includes(PROJECT_NAME))
    const refresh = () => wrapper?.find('[data-testid^="refresh-project-deletion-"]')
    await refresh()?.trigger('click')
    await vi.waitFor(() => expect(deletionListResponses).toBe(2))
    await vi.waitFor(() => expect(deletion()?.text()).toContain('排队中'))
    await refresh()?.trigger('click')
    await vi.waitFor(() => expect(deletionListResponses).toBe(3))
    await vi.waitFor(() => expect(deletion()?.text()).toContain('删除中'))
    await refresh()?.trigger('click')
    await vi.waitFor(() => expect(deletionListResponses).toBe(4))
    await vi.waitFor(() => expect(deletion()).toBeUndefined())
  })
})
