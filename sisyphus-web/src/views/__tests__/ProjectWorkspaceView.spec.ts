import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { createMemoryHistory, createRouter, type Router } from 'vue-router'
import { NMessageProvider } from 'naive-ui'
import { defineComponent, h } from 'vue'
import { http, HttpResponse } from 'msw'

import ProjectWorkspaceView from '@/views/ProjectWorkspaceView.vue'
import { i18n, setLocale } from '@/i18n'
import { server } from '@/mocks/node'

const project = {
  id: 1,
  name: 'demo',
  scm_type: 'git',
  scm_url: 'https://github.com/acme/demo.git',
  default_branch: 'main',
  created_at: 1,
  updated_at: 2,
  pipeline_count: 7,
  effective_role: 'admin',
}

const WorkspaceWrapper = defineComponent({
  setup() { return () => h(NMessageProvider, () => h(ProjectWorkspaceView)) },
})

function stats(status: string | null, number = 1) {
  return {
    window: 1,
    total_builds: status ? 1 : 0,
    terminal_count: status && !['queued', 'running'].includes(status) ? 1 : 0,
    succeeded_count: status === 'succeeded' ? 1 : 0,
    success_rate: null,
    avg_duration_ms: null,
    latest_build: status ? { number, status, trigger: 'manual', started_at: 1000, finished_at: ['queued', 'running'].includes(status) ? null : 2000 } : null,
  }
}

describe('ProjectWorkspaceView 项目交付工作台（#149）', () => {
  let router: Router
  let wrapper: VueWrapper

  beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
  afterAll(() => server.close())

  beforeEach(async () => {
    setLocale('zh-CN')
    const pinia = createPinia()
    setActivePinia(pinia)
    router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/projects', name: 'projects', component: { template: '<div />' } },
        { path: '/projects/:name', name: 'project-detail', component: { template: '<div />' } },
        { path: '/projects/:name/pipelines', name: 'project-pipelines', component: { template: '<div />' } },
        { path: '/projects/:name/builds', name: 'project-builds', component: { template: '<div />' } },
        { path: '/projects/:name/settings', name: 'project-settings', component: { template: '<div />' } },
        { path: '/projects/:name/pipelines/:pipeline', name: 'pipeline-edit', component: { template: '<div />' } },
        { path: '/projects/:name/pipelines/:pipeline/builds', name: 'build-list', component: { template: '<div />' } },
        { path: '/projects/:name/pipelines/:pipeline/builds/:number', name: 'build-detail', component: { template: '<div />' } },
      ],
    })
    server.use(
      http.get('/api/v1/projects/demo', () => HttpResponse.json(project)),
      http.get('/api/v1/pipelines', () => HttpResponse.json({ items: ['run', 'queue', 'fail', 'timeout', 'success', 'cancel', 'never'].map((pipeline) => ({ project: 'demo', pipeline, updated_at: 1 })), total: 7 })),
      ...Object.entries({ run: 'running', queue: 'queued', fail: 'failed', timeout: 'timeout', success: 'succeeded', cancel: 'cancelled', never: null }).map(([name, status], index) =>
        http.get(`/api/v1/projects/demo/pipelines/${name}/stats`, () => HttpResponse.json(stats(status, index + 1))),
      ),
      http.get('/api/v1/projects/demo/builds', ({ request }) => {
        const limit = Number(new URL(request.url).searchParams.get('limit') ?? 20)
        const items = Array.from({ length: 6 }, (_, index) => ({ number: 6 - index, pipeline_name: `p${6 - index}`, status: 'succeeded', trigger: 'manual', trigger_by: 'alice', attempt: 1, started_at: 1000, finished_at: 2000, cancelled_at: null, updated_at: 6000 - index }))
        return HttpResponse.json({ items: items.slice(0, limit), total: items.length, page: 1, limit })
      }),
    )
    await router.push('/projects/demo')
    await router.isReady()
    wrapper = mount(WorkspaceWrapper, { attachTo: document.body, global: { plugins: [pinia, router, i18n] } })
  })

  afterEach(() => { wrapper.unmount(); server.resetHandlers(); document.body.innerHTML = '' })

  it('旧 URL 是概览；摘要按最新构建计数并导航到查询筛选，最近构建只显示五条', async () => {
    await vi.waitFor(() => expect(wrapper.find('[data-testid="project-summary"]').exists()).toBe(true))
    expect(wrapper.get('[data-testid="summary-running"]').text()).toContain('1')
    expect(wrapper.get('[data-testid="summary-queued"]').text()).toContain('1')
    expect(wrapper.get('[data-testid="summary-attention"]').text()).toContain('2')
    expect(wrapper.get('[data-testid="summary-pipelines"]').text()).toContain('7')
    await vi.waitFor(() => expect(wrapper.findAll('[data-testid^="recent-build-"]')).toHaveLength(5))
    await wrapper.get('[data-testid="summary-attention"]').trigger('click')
    await vi.waitFor(() => expect(router.currentRoute.value).toMatchObject({ name: 'project-pipelines', query: { status: 'attention' } }))
  })

  it('四个项目子路由均可深链并共享项目标题区', async () => {
    for (const [path, testId] of [['/projects/demo', 'project-overview'], ['/projects/demo/pipelines', 'project-pipelines'], ['/projects/demo/builds', 'project-builds'], ['/projects/demo/settings', 'project-settings']] as const) {
      await router.push(path)
      await vi.waitFor(() => expect(wrapper.find(`[data-testid="${testId}"]`).exists()).toBe(true))
      expect(wrapper.get('[data-testid="workspace-project-title"]').text()).toBe('demo')
    }
  })

  it('无 Pipeline 显示零值摘要和合并空态，只有 admin 显示新建入口', async () => {
    server.use(
      http.get('/api/v1/projects/demo', () => HttpResponse.json({ ...project, pipeline_count: 0 })),
      http.get('/api/v1/pipelines', () => HttpResponse.json({ items: [], total: 0 })),
      http.get('/api/v1/projects/demo/builds', () => HttpResponse.json({ items: [], total: 0, page: 1, limit: 5 })),
    )
    wrapper.unmount()
    wrapper = mount(WorkspaceWrapper, { attachTo: document.body, global: { plugins: [createPinia(), router, i18n] } })
    await vi.waitFor(() => expect(wrapper.find('[data-testid="overview-empty-project"]').exists()).toBe(true))
    expect(wrapper.findAll('.summary-card strong').map((node) => node.text())).toEqual(['0', '0', '0', '0'])
    expect(wrapper.find('[data-testid="workspace-new-pipeline"]').exists()).toBe(true)
  })
})
