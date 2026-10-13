import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { mount, type VueWrapper } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { createMemoryHistory, createRouter, type Router } from 'vue-router'
import { NMessageProvider } from 'naive-ui'
import { defineComponent, h } from 'vue'
import { http, HttpResponse } from 'msw'

import ProjectWorkspaceView from '@/views/ProjectWorkspaceView.vue'
import ProjectWorkspacePipelines from '@/views/ProjectWorkspacePipelines.vue'
import type { ProjectDetailResponse } from '@/api/types'
import { i18n, setLocale } from '@/i18n'
import { server } from '@/mocks/node'

const project: ProjectDetailResponse = {
  id: 1, name: 'demo', scm_type: 'none', scm_url: '', default_branch: null,
  created_at: 1, updated_at: 2, pipeline_count: 2, effective_role: 'viewer',
}
const Workspace = defineComponent({
  setup: () => () => h(NMessageProvider, () => h(ProjectWorkspaceView)),
})
function stats(status = 'queued', number = 7) {
  return {
    window: 20, total_builds: 7, terminal_count: 6, succeeded_count: 6,
    success_rate: 100, avg_duration_ms: 1000,
    latest_build: { number, status, trigger: 'manual', started_at: 1000, finished_at: null },
  }
}
function failure() {
  return HttpResponse.json({ code: 'INTERNAL', message: '暂时不可用', detail: null }, { status: 500 })
}

describe('项目工作台流水线运行快照（#220）', () => {
  let router: Router
  let wrapper: VueWrapper

  beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
  afterAll(() => server.close())
  beforeEach(async () => {
    setLocale('zh-CN')
    const topbar = document.createElement('div')
    topbar.className = 'app-topbar-right'
    document.body.appendChild(topbar)
    router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/projects', name: 'projects', component: { template: '<div />' } },
        { path: '/projects/:name/pipelines', name: 'project-pipelines', component: Workspace },
        { path: '/projects/:name', name: 'project-detail', component: { template: '<div />' } },
        { path: '/projects/:name/builds', name: 'project-builds', component: { template: '<div />' } },
        { path: '/projects/:name/settings', name: 'project-settings', component: { template: '<div />' } },
        { path: '/projects/:name/pipelines/:pipeline/builds', name: 'build-list', component: { template: '<div />' } },
      ],
    })
    server.use(
      http.get('/api/v1/projects/:name', ({ params }) => HttpResponse.json({ ...project, name: params.name })),
      http.get('/api/v1/pipelines', () => HttpResponse.json({ items: [
        { project: 'demo', pipeline: 'main', updated_at: 1 },
        { project: 'demo', pipeline: 'release', updated_at: 1 },
        { project: 'other', pipeline: 'deploy', updated_at: 1 },
      ], total: 3 })),
      http.get('/api/v1/projects/:project/pipelines/:pipeline/stats', ({ params }) =>
        HttpResponse.json(stats(params.pipeline === 'main' ? 'queued' : 'succeeded'))),
    )
    await router.push('/projects/demo/pipelines')
    await router.isReady()
  })
  afterEach(() => {
    wrapper?.unmount()
    server.resetHandlers()
    vi.useRealTimers()
    vi.restoreAllMocks()
    document.body.innerHTML = ''
  })
  function render() {
    wrapper = mount(defineComponent({ template: '<router-view />' }), {
      global: { plugins: [createPinia(), router, i18n] },
    })
  }

  it('切换项目后旧项目的慢响应不能覆盖新行或继承筛选', async () => {
    let release!: () => void
    let started = false
    let completed = false
    const gate = new Promise<void>(resolve => { release = resolve })
    server.use(http.get('/api/v1/projects/demo/pipelines/main/stats', async () => {
      started = true
      await gate
      completed = true
      return HttpResponse.json(stats('queued', 99))
    }))
    await router.replace('/projects/demo/pipelines?search=main&status=queued')
    render()
    try {
      await vi.waitFor(() => expect(started).toBe(true))
      await router.push('/projects/other/pipelines?search=main&status=queued')
      await vi.waitFor(() => expect(wrapper.find('[data-testid="workspace-pipeline-deploy"]').exists()).toBe(true))
      release()
      await vi.waitFor(() => expect(completed).toBe(true))
      expect(router.currentRoute.value.query).toEqual({})
      expect(wrapper.findAll('.pipeline-row').map(row => row.attributes('aria-label'))).toEqual(['deploy'])
      expect(wrapper.text()).not.toContain('#99')
    } finally { release() }
  })

  it('手动刷新失败保留已知行、局部错误与 URL 筛选，重试后恢复', async () => {
    const clock = vi.spyOn(Date, 'now').mockReturnValue(Date.parse('2026-10-13T10:00:00.000Z'))
    let failing = false
    server.use(
      http.get('/api/v1/projects/demo/pipelines/main/stats', () =>
        failing ? failure() : HttpResponse.json(stats('running'))),
      http.get('/api/v1/projects/demo/pipelines/main/builds/7', () => HttpResponse.json({
        number: 7, status: 'running', attempt: 1, elapsed_ms: 1000, stages: [],
      })),
    )
    await router.replace('/projects/demo/pipelines?search=main&status=running')
    render()
    await vi.waitFor(() => expect(wrapper.get('[data-testid="workspace-pipeline-main"]').text()).toContain('#7'))
    failing = true
    clock.mockReturnValue(Date.parse('2026-10-13T11:00:00.000Z'))
    await wrapper.get('[data-testid="workspace-refresh"]').trigger('click')
    await vi.waitFor(() => expect(wrapper.get('[data-testid="workspace-pipeline-main"]').text()).toContain('部分更新失败'))
    expect(wrapper.get('[data-testid="workspace-pipeline-main"]').text()).toContain('#7')
    expect(wrapper.get('[data-testid="workspace-pipeline-main"]').text()).toContain('运行中')
    expect(wrapper.get('[data-testid="workspace-pipeline-main"]').text()).toContain('上次成功更新')
    expect(wrapper.get('[data-testid="workspace-pipeline-main"] time').attributes('datetime')).toBe('2026-10-13T10:00:00.000Z')
    expect(wrapper.find('[data-testid="project-pipelines-error"]').exists()).toBe(false)
    expect(router.currentRoute.value.query).toEqual({ search: 'main', status: 'running' })
    failing = false
    await wrapper.get('[data-testid="workspace-refresh"]').trigger('click')
    await vi.waitFor(() => expect(wrapper.get('[data-testid="workspace-pipeline-main"]').text()).not.toContain('部分更新失败'))
  })

  it('同一流水线分区的 project prop 切换会立即丢弃旧 scope', async () => {
    let release!: () => void
    let started = false
    let completed = false
    const gate = new Promise<void>(resolve => { release = resolve })
    server.use(http.get('/api/v1/projects/demo/pipelines/main/stats', async () => {
      started = true
      await gate
      completed = true
      return HttpResponse.json(stats('queued', 99))
    }))
    wrapper = mount(ProjectWorkspacePipelines, {
      props: { project },
      global: { plugins: [router, i18n] },
    })
    try {
      await vi.waitFor(() => expect(started).toBe(true))
      await wrapper.setProps({ project: { ...project, name: 'other' } })
      await vi.waitFor(() => expect(wrapper.find('[data-testid="workspace-pipeline-deploy"]').exists()).toBe(true))
      release()
      await vi.waitFor(() => expect(completed).toBe(true))
      expect(wrapper.findAll('.pipeline-row').map(row => row.attributes('aria-label'))).toEqual(['deploy'])
      expect(wrapper.text()).not.toContain('#99')
    } finally { release() }
  })

  it('旧项目基本信息的迟到响应不能重新挂载旧流水线 scope', async () => {
    let release!: () => void
    let started = false
    let completed = false
    const gate = new Promise<void>(resolve => { release = resolve })
    server.use(http.get('/api/v1/projects/demo', async () => {
      started = true
      await gate
      completed = true
      return HttpResponse.json(project)
    }))
    render()
    try {
      await vi.waitFor(() => expect(started).toBe(true))
      await router.push('/projects/other/pipelines')
      await vi.waitFor(() => expect(wrapper.get('[data-testid="workspace-project-title"]').text()).toBe('other'))
      await vi.waitFor(() => expect(wrapper.find('[data-testid="workspace-pipeline-deploy"]').exists()).toBe(true))
      release()
      await vi.waitFor(() => expect(completed).toBe(true))
      expect(wrapper.get('[data-testid="workspace-project-title"]').text()).toBe('other')
      expect(wrapper.findAll('.pipeline-row').map(row => row.attributes('aria-label'))).toEqual(['deploy'])
    } finally { release() }
  })

  it('live 快照刷新保留 query 与排序，隐藏恢复后显示更新并在终态停下', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'] })
    let visibility: DocumentVisibilityState = 'visible'
    vi.spyOn(document, 'visibilityState', 'get').mockImplementation(() => visibility)
    let status = 'queued'
    let number = 7
    server.use(
      http.get('/api/v1/projects/demo/pipelines/main/stats', () => HttpResponse.json(stats(status, number))),
      http.get('/api/v1/projects/demo/pipelines/main/builds/:number', () => HttpResponse.json({
        number, status, attempt: 1, elapsed_ms: 1000, stages: [],
      })),
    )
    await router.replace('/projects/demo/pipelines?search=m&status=queued')
    render()
    await vi.waitFor(() => expect(wrapper.get('[data-testid="project-pipelines"]').attributes('aria-busy')).toBe('false'))
    expect(wrapper.get('[data-testid="workspace-pipeline-main"]').text()).toContain('#7')
    number = 8
    await vi.advanceTimersByTimeAsync(5000)
    await vi.waitFor(() => expect(wrapper.get('[data-testid="workspace-pipeline-main"]').text()).toContain('#8'))
    expect(router.currentRoute.value.query).toEqual({ search: 'm', status: 'queued' })
    await router.replace('/projects/demo/pipelines')
    visibility = 'hidden'
    document.dispatchEvent(new Event('visibilitychange'))
    status = 'running'
    number = 9
    await vi.advanceTimersByTimeAsync(10000)
    expect(wrapper.get('[data-testid="workspace-pipeline-main"]').text()).toContain('#8')
    visibility = 'visible'
    document.dispatchEvent(new Event('visibilitychange'))
    await vi.waitFor(() => expect(wrapper.get('[data-testid="workspace-pipeline-main"]').text()).toContain('运行中'))
    expect(wrapper.findAll('.pipeline-row').map(row => row.attributes('aria-label'))).toEqual(['main', 'release'])
    status = 'succeeded'
    await vi.advanceTimersByTimeAsync(5000)
    await vi.waitFor(() => expect(wrapper.get('[data-testid="workspace-pipeline-main"]').text()).toContain('成功'))
    number = 10
    await vi.advanceTimersByTimeAsync(10000)
    expect(wrapper.get('[data-testid="workspace-pipeline-main"]').text()).toContain('#9')
  })

  it('单条统计不可用保留其他行，并区分未知与从未运行', async () => {
    server.use(http.get('/api/v1/projects/demo/pipelines/main/stats', failure))
    render()
    await vi.waitFor(() => expect(wrapper.get('[data-testid="workspace-pipeline-main"]').text()).toContain('部分更新失败'))
    expect(wrapper.get('[data-testid="workspace-pipeline-main"]').text()).not.toContain('未运行')
    expect(wrapper.get('[data-testid="workspace-pipeline-release"]').text()).toContain('#7')
    expect(wrapper.find('[data-testid="project-pipelines-error"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="project-pipelines-runtime-status"] button').exists()).toBe(true)
  })

  it('清单首载错误可重试，成功空清单显示既有空态', async () => {
    server.use(http.get('/api/v1/pipelines', failure))
    render()
    await vi.waitFor(() => expect(wrapper.find('[data-testid="project-pipelines-error"]').exists()).toBe(true))
    expect(wrapper.text()).not.toContain('尚无流水线')
    server.use(http.get('/api/v1/pipelines', () => HttpResponse.json({ items: [], total: 0 })))
    await wrapper.get('[data-testid="project-pipelines-error"] button').trigger('click')
    await vi.waitFor(() => expect(wrapper.find('[data-testid="project-pipelines-error"]').exists()).toBe(false))
    await vi.waitFor(() => expect(wrapper.get('[data-testid="project-pipelines"]').text()).toContain('尚无流水线'))
  })

  it.each(['viewer', 'runner', 'admin'])('%s 保留只读流水线概况、英文显示和键盘导航', async (role) => {
    setLocale('en-US')
    server.use(http.get('/api/v1/projects/demo', () => HttpResponse.json({ ...project, effective_role: role })))
    render()
    await vi.waitFor(() => expect(wrapper.get('[data-testid="project-pipelines"]').attributes('aria-busy')).toBe('false'))
    const row = wrapper.get('[data-testid="workspace-pipeline-main"]')
    expect(row.text()).toContain('Queued')
    expect(wrapper.get('.pipeline-table').findAll('button')).toHaveLength(0)
    await row.trigger(role === 'runner' ? 'keydown.space' : 'keydown.enter')
    await vi.waitFor(() => expect(router.currentRoute.value.name).toBe('build-list'))
    expect(router.currentRoute.value.params).toMatchObject({ name: 'demo', pipeline: 'main' })
  })
})
