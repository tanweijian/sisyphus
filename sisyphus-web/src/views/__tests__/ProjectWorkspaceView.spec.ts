import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { createMemoryHistory, createRouter, type Router } from 'vue-router'
import { NMessageProvider, NSelect } from 'naive-ui'
import { defineComponent, h } from 'vue'
import { http, HttpResponse } from 'msw'

import ProjectWorkspaceView from '@/views/ProjectWorkspaceView.vue'
import { i18n, setLocale } from '@/i18n'
import { server } from '@/mocks/node'
import { selectNextOption } from '@/test/selectOption'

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

describe('ProjectWorkspaceView 项目交付工作台（#149/#150）', () => {
  let router: Router
  let wrapper: VueWrapper

  beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
  afterAll(() => server.close())

  beforeEach(async () => {
    setLocale('zh-CN')
    const topbarActions = document.createElement('div')
    topbarActions.className = 'app-topbar-right'
    document.body.appendChild(topbarActions)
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

  afterEach(() => { wrapper.unmount(); server.resetHandlers(); vi.useRealTimers(); vi.restoreAllMocks(); document.body.innerHTML = '' })

  it('旧 URL 是概览；只预览最近五条构建，流水线详情留在专属分区', async () => {
    await vi.waitFor(() => expect(wrapper.get('[data-testid="workspace-scm-badge"]').text()).toContain('GIT'))
    expect(wrapper.get('[data-testid="workspace-repository"]').text()).toContain('github.com/acme/demo')
    expect(wrapper.get('[data-testid="workspace-repo-link"]').text()).toContain('https://github.com/acme/demo.git')
    expect(wrapper.findAll('.workspace-tabs .n-icon')).toHaveLength(4)
    expect(wrapper.find('[data-testid="pipeline-health"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="project-summary"]').exists()).toBe(false)
    const context = wrapper.get('[data-testid="overview-project-context"]')
    expect(context.text()).toContain('项目建立时间')
    expect(context.text()).toContain('总流水线数量7')
    expect(context.text()).toContain('总构建次数6')
    expect(context.text()).toContain('最新一次执行')
    expect(context.text()).not.toContain('默认分支')
    expect(context.text()).not.toContain('我的权限')
    await vi.waitFor(() => expect(wrapper.findAll('[data-testid^="recent-build-"]')).toHaveLength(5))
    expect(wrapper.get('[data-testid="overview-latest-execution"]').text()).toContain('1970-01-01')
    expect(wrapper.get('[data-testid="recent-build-p6-6"]').text()).not.toContain('Attempt')
    expect(wrapper.get('.recent-head').text()).toContain('触发源')
    expect(wrapper.get('.recent-head').text()).toContain('构建号')
    expect(wrapper.get('.recent-head').text()).toContain('触发人')
    expect(wrapper.get('[data-testid="recent-build-p6-6"] .recent-pipeline').text()).toBe('p6')
    expect(wrapper.get('[data-testid="recent-build-p6-6"] .recent-number').text()).toBe('#6')
    expect(wrapper.get('[data-testid="recent-build-p6-6"]').text()).not.toContain('demo')
    await wrapper.get('.workspace-tabs a[href="/projects/demo/pipelines"]').trigger('click')
    await vi.waitFor(() => expect(wrapper.find('[data-testid="project-pipelines"]').exists()).toBe(true))
  })

  it('项目不可见时显示同形 404，并保留返回项目库入口', async () => {
    server.use(http.get('/api/v1/projects/ghost', () => HttpResponse.json({ code: 'NOT_FOUND' }, { status: 404 })))
    await router.push('/projects/ghost')
    await vi.waitFor(() => expect(wrapper.find('[data-testid="project-workspace-notfound"]').exists()).toBe(true))
    expect(wrapper.text()).toContain('项目不存在或无权访问')
    expect(wrapper.get('[data-testid="project-workspace-notfound"] a').attributes('href')).toBe('/projects')
  })

  it('最近构建 live 刷新保留已知列表；局部失败可重试，行进入构建详情', async () => {
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] })
    vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible')
    let reads = 0
    let release!: () => void
    const gate = new Promise<void>(resolve => { release = resolve })
    const row = { number: 7, pipeline_name: 'main', status: 'running', trigger: 'manual', trigger_by: 'alice', attempt: 1, started_at: 1000, finished_at: null, cancelled_at: null, updated_at: 2000 }
    server.use(http.get('/api/v1/projects/demo/builds', async () => {
      if (++reads === 2) {
        await gate
        return HttpResponse.json({ code: 'INTERNAL', message: '刷新暂不可用' }, { status: 500 })
      }
      return HttpResponse.json({ items: [row], total: 1, page: 1, limit: 5 })
    }))
    await vi.waitFor(() => expect(wrapper.find('[data-testid="recent-build-main-7"]').exists()).toBe(true))
    await vi.advanceTimersByTimeAsync(5000)
    await vi.waitFor(() => expect(reads).toBe(2))
    expect(wrapper.find('[data-testid="recent-build-main-7"]').exists()).toBe(true)
    expect(wrapper.find('.card-skeleton').exists()).toBe(false)
    release()
    await vi.waitFor(() => expect(wrapper.find('[data-testid="overview-builds-error"]').exists()).toBe(true))
    expect(wrapper.find('[data-testid="recent-build-main-7"]').exists()).toBe(true)
    await wrapper.get('[data-testid="overview-builds-error"] button').trigger('click')
    await vi.waitFor(() => expect(wrapper.find('[data-testid="overview-builds-error"]').exists()).toBe(false))
    await wrapper.get('[data-testid="recent-build-main-7"]').trigger('click')
    await vi.waitFor(() => expect(router.currentRoute.value.name).toBe('build-detail'))
    expect(router.currentRoute.value.params).toMatchObject({ name: 'demo', pipeline: 'main', number: '7' })
  })

  it('四个项目子路由均可深链并共享项目标题区', async () => {
    for (const [path, testId] of [['/projects/demo', 'project-overview'], ['/projects/demo/pipelines', 'project-pipelines'], ['/projects/demo/builds', 'project-builds'], ['/projects/demo/settings', 'project-settings']] as const) {
      await router.push(path)
      await vi.waitFor(() => expect(wrapper.find(`[data-testid="${testId}"]`).exists()).toBe(true))
      expect(wrapper.get('[data-testid="workspace-project-title"]').text()).toBe('demo')
      expect(wrapper.find('.workspace-section-heading').exists()).toBe(false)
      expect(wrapper.find('[data-testid="workspace-refresh"]').exists()).toBe(testId !== 'project-overview')
    }
  })

  it('设置中自降权限后回读有效角色，收起管理区与新建入口', async () => {
    let downgraded = false
    server.use(
      http.get('/api/v1/projects/demo', () => HttpResponse.json({ ...project, effective_role: downgraded ? 'viewer' : 'admin' })),
      http.get('/api/v1/projects/demo/members', () => HttpResponse.json([{ user_id: 2, username: 'alice', role: 'admin' }])),
      http.get('/api/v1/users/directory', () => HttpResponse.json([{ id: 2, username: 'alice' }])),
      http.put('/api/v1/projects/demo/members', async ({ request }) => {
        const members = await request.json()
        expect(members).toEqual([{ username: 'alice', role: 'viewer' }])
        downgraded = true
        return HttpResponse.json(members)
      }),
    )
    await router.push('/projects/demo/settings')
    await vi.waitFor(() => expect(wrapper.find('[data-testid="settings-member-alice"]').exists()).toBe(true))
    // Role options wrap from admin to viewer.
    await selectNextOption(wrapper, '[data-testid="settings-member-alice"]')
    await wrapper.get('[data-testid="settings-members-save"]').trigger('click')
    await vi.waitFor(() => expect(wrapper.find('[data-testid="settings-members"]').exists()).toBe(false))
    expect(wrapper.find('[data-testid="settings-credentials"]').exists()).toBe(false)
    expect(document.querySelector('[data-testid="workspace-new-pipeline"]')).toBeNull()
    expect(wrapper.find('[data-testid="settings-basic-edit"]').exists()).toBe(false)
  })

  it('流水线名称搜索与状态筛选由 URL 恢复，切换项目时不继承旧筛选', async () => {
    server.use(
      http.get('/api/v1/projects/other', () => HttpResponse.json({ ...project, id: 2, name: 'other' })),
      http.get('/api/v1/pipelines', () => HttpResponse.json({
        items: [
          { project: 'demo', pipeline: 'run', updated_at: 1 },
          { project: 'demo', pipeline: 'fail', updated_at: 1 },
          { project: 'other', pipeline: 'deploy', updated_at: 1 },
        ],
        total: 3,
      })),
      http.get('/api/v1/projects/other/pipelines/deploy/stats', () => HttpResponse.json(stats('succeeded', 8))),
    )

    await router.push('/projects/demo/pipelines?search=run&status=running')
    await vi.waitFor(() => expect(wrapper.find('[data-testid="workspace-pipeline-run"]').exists()).toBe(true))
    expect(wrapper.find('[data-testid="workspace-pipeline-fail"]').exists()).toBe(false)

    await wrapper.get('[data-testid="pipeline-search"] input').setValue('fail')
    const statusFilter = wrapper.findAllComponents(NSelect)
      .find((select) => select.attributes('data-testid') === 'pipeline-status-filter')
    expect(statusFilter).toBeDefined()
    await statusFilter!.vm.$emit('update:value', 'attention')
    await vi.waitFor(() => expect(router.currentRoute.value.query).toEqual({ search: 'fail', status: 'attention' }))

    await vi.waitFor(() => expect(wrapper.find('[data-testid="workspace-pipeline-fail"]').exists()).toBe(true))
    await router.push('/projects/demo')
    router.back()
    await vi.waitFor(() => expect(router.currentRoute.value.query).toEqual({ search: 'fail', status: 'attention' }))
    await vi.waitFor(() => expect(wrapper.find('[data-testid="workspace-pipeline-fail"]').exists()).toBe(true))
    router.forward()
    await vi.waitFor(() => expect(router.currentRoute.value.name).toBe('project-detail'))
    router.back()
    await vi.waitFor(() => expect(router.currentRoute.value.query).toEqual({ search: 'fail', status: 'attention' }))

    await router.push('/projects/other/pipelines?search=run&status=running')
    await vi.waitFor(() => expect(router.currentRoute.value.params.name).toBe('other'))
    await vi.waitFor(() => expect(router.currentRoute.value.query).toEqual({}))
    await vi.waitFor(() => expect(wrapper.find('[data-testid="workspace-pipeline-deploy"]').exists()).toBe(true))
  })

  it('点击流水线整行进入该流水线的构建记录', async () => {
    await router.push('/projects/demo/pipelines')
    await vi.waitFor(() => expect(wrapper.find('[data-testid="workspace-pipeline-success"]').exists()).toBe(true))

    await wrapper.get('[data-testid="workspace-pipeline-success"]').trigger('click')

    await vi.waitFor(() => expect(router.currentRoute.value.name).toBe('build-list'))
    expect(router.currentRoute.value.params).toMatchObject({ name: 'demo', pipeline: 'success' })
  })

  it('流水线分区是只读概况，不展示运行、停止、重跑或编辑操作', async () => {
    await router.push('/projects/demo/pipelines')
    await vi.waitFor(() => expect(wrapper.find('[data-testid="workspace-pipeline-run"]').exists()).toBe(true))

    const section = wrapper.get('.pipeline-table')
    expect(section.get('h3').text()).toBe('流水线概况')
    expect(section.findAll('button')).toHaveLength(0)
    expect(section.text()).not.toContain('停止 #')
    expect(section.text()).not.toContain('更多')
    expect(section.text()).not.toContain('从失败任务重跑')
    expect(section.text()).not.toContain('编辑流水线')
  })

  it('默认按需关注、运行中、排队中、其余排序，同组按名称排序', async () => {
    await router.push('/projects/demo/pipelines')
    await vi.waitFor(() => expect(wrapper.findAll('[data-testid^="workspace-pipeline-"]')).toHaveLength(7))
    await vi.waitFor(() => expect(wrapper.get('[data-testid="project-pipelines"]').attributes('aria-busy')).toBe('false'))

    expect(wrapper.findAll('[data-testid^="workspace-pipeline-"]').map((row) =>
      row.attributes('data-testid')?.replace('workspace-pipeline-', '') ?? '',
    )).toEqual(['fail', 'timeout', 'run', 'queue', 'cancel', 'never', 'success'])
  })

  it('无构建显示最近构建空态，只有 admin 显示新建入口', async () => {
    server.use(
      http.get('/api/v1/projects/demo', () => HttpResponse.json({ ...project, pipeline_count: 0 })),
      http.get('/api/v1/pipelines', () => HttpResponse.json({ items: [], total: 0 })),
      http.get('/api/v1/projects/demo/builds', () => HttpResponse.json({ items: [], total: 0, page: 1, limit: 5 })),
    )
    wrapper.unmount()
    wrapper = mount(WorkspaceWrapper, { attachTo: document.body, global: { plugins: [createPinia(), router, i18n] } })
    await vi.waitFor(() => expect(wrapper.find('[data-testid="overview-no-builds"]').exists()).toBe(true))
    expect(wrapper.get('[data-testid="overview-no-builds"]').text()).toContain('还没有构建记录')
    expect(wrapper.get('[data-testid="overview-project-context"]').text()).toContain('总流水线数量0')
    expect(wrapper.get('[data-testid="overview-build-total"]').text()).toContain('总构建次数0')
    expect(wrapper.get('[data-testid="overview-latest-execution"]').text()).toContain('暂无执行')
    expect(wrapper.find('[data-testid="project-summary"]').exists()).toBe(false)
    expect(document.querySelector('[data-testid="workspace-new-pipeline"]')).not.toBeNull()
  })

  it('项目权限读取失败时不展示写操作，重试成功后恢复项目上下文', async () => {
    let reads = 0
    server.use(
      http.get('/api/v1/projects/demo', () => {
        reads += 1
        return reads === 1
          ? HttpResponse.json({ code: 'INTERNAL', message: '权限读取失败' }, { status: 500 })
          : HttpResponse.json(project)
      }),
    )
    wrapper.unmount()
    wrapper = mount(WorkspaceWrapper, { attachTo: document.body, global: { plugins: [createPinia(), router, i18n] } })

    await vi.waitFor(() => expect(wrapper.find('[data-testid="project-workspace-error"]').exists()).toBe(true))
    expect(document.querySelector('[data-testid="workspace-new-pipeline"]')).toBeNull()
    expect(wrapper.find('[data-testid="project-settings"]').exists()).toBe(false)

    await wrapper.get('[data-testid="project-workspace-retry"]').trigger('click')
    await vi.waitFor(() => expect(wrapper.find('[data-testid="workspace-project-title"]').text()).toBe('demo'))
    expect(document.querySelector('[data-testid="workspace-new-pipeline"]')).not.toBeNull()
  })
})
