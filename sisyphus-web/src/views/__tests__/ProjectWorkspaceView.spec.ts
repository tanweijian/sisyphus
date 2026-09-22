import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { createMemoryHistory, createRouter, type Router } from 'vue-router'
import { NDropdown, NMessageProvider, NSelect } from 'naive-ui'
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

describe('ProjectWorkspaceView 项目交付工作台（#149/#150）', () => {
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
    expect(context.text()).toContain('最新一次执行')
    expect(context.text()).not.toContain('默认分支')
    expect(context.text()).not.toContain('我的权限')
    await vi.waitFor(() => expect(wrapper.findAll('[data-testid^="recent-build-"]')).toHaveLength(5))
    expect(wrapper.get('[data-testid="overview-latest-execution"]').text()).toContain('1970-01-01')
    expect(wrapper.get('[data-testid="recent-build-p6-6"]').text()).not.toContain('Attempt')
    expect(wrapper.get('.recent-head').text()).toContain('触发源')
    await wrapper.get('.workspace-tabs a[href="/projects/demo/pipelines"]').trigger('click')
    await vi.waitFor(() => expect(wrapper.find('[data-testid="project-pipelines"]').exists()).toBe(true))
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

  it('参数化运行按类型展示控件，失败保留输入且提交期间防止重复请求', async () => {
    let triggerCalls = 0
    let triggerBody: unknown = null
    server.use(
      http.get('/api/v1/projects/demo/pipelines/success', () => HttpResponse.json({
        definition: {
          name: 'success',
          parameters: [
            { name: 'VERSION', type: 'string', required: true, default: '1.0' },
            { name: 'RETRIES', type: 'number', default: 2 },
            { name: 'DRY_RUN', type: 'bool', default: false },
            { name: 'CHANNEL', type: 'enum', choices: ['stable', 'beta'], default: 'stable' },
          ],
          stages: [],
        },
        revision: 1,
        operator: 'admin',
        updated_at: 1,
      })),
      http.post('/api/v1/projects/demo/pipelines/success/builds', async ({ request }) => {
        triggerCalls += 1
        triggerBody = await request.json()
        await new Promise((resolve) => setTimeout(resolve, 40))
        return HttpResponse.json({ code: 'INTERNAL', message: 'trigger failed' }, { status: 500 })
      }),
    )
    await router.push('/projects/demo/pipelines')
    await vi.waitFor(() => expect(wrapper.find('[data-testid="workspace-pipeline-success"]').exists()).toBe(true))

    const row = wrapper.get('[data-testid="workspace-pipeline-success"]')
    const run = row.findAll('button').find((button) => button.text().trim() === '运行')
    expect(run).toBeDefined()
    await run!.trigger('click')
    await vi.waitFor(() => expect(document.querySelector('.n-modal')).toBeTruthy())

    const item = (name: string) => [...document.querySelectorAll('.n-form-item')]
      .find((node) => node.textContent?.includes(name))
    expect(item('VERSION')?.querySelector('.n-input')).toBeTruthy()
    expect(item('RETRIES')?.querySelector('.n-input-number')).toBeTruthy()
    expect(item('DRY_RUN')?.querySelector('.n-switch')).toBeTruthy()
    expect(item('CHANNEL')?.querySelector('.n-select')).toBeTruthy()

    const version = item('VERSION')?.querySelector('input') as HTMLInputElement
    version.value = '2.0'
    version.dispatchEvent(new Event('input', { bubbles: true }))
    const submit = [...document.querySelectorAll('.n-modal button')]
      .find((button) => button.textContent?.trim() === '运行') as HTMLButtonElement
    submit.click()
    submit.click()

    await vi.waitFor(() => expect(document.querySelector('.n-modal [role="alert"]')).toBeTruthy())
    expect(triggerCalls).toBe(1)
    expect(triggerBody).toEqual({
      params: { VERSION: '2.0', RETRIES: '2', DRY_RUN: 'false', CHANNEL: 'stable' },
      branch: 'main',
    })
    expect((item('VERSION')?.querySelector('input') as HTMLInputElement).value).toBe('2.0')
  })

  it('参数运行弹窗关闭后恢复到触发按钮焦点', async () => {
    server.use(
      http.get('/api/v1/projects/demo/pipelines/success', () => HttpResponse.json({
        definition: { name: 'success', parameters: [{ name: 'VERSION', type: 'string', default: '1.0' }], stages: [] },
        revision: 1,
        operator: 'admin',
        updated_at: 1,
      })),
    )
    await router.push('/projects/demo/pipelines')
    await vi.waitFor(() => expect(wrapper.find('[data-testid="workspace-pipeline-success"]').exists()).toBe(true))

    const run = wrapper.get('[data-testid="workspace-pipeline-success"]')
      .findAll('button').find((button) => button.text().trim() === '运行')!
    run.element.focus()
    await run.trigger('click')
    await vi.waitFor(() => expect(document.querySelector('.n-modal')).toBeTruthy())

    const cancel = [...document.querySelectorAll('.n-modal button')]
      .find((button) => button.textContent?.trim() === '取消') as HTMLButtonElement
    cancel.click()
    await vi.waitFor(() => expect((document.querySelector('.n-modal') as HTMLElement).style.display).toBe('none'))
    await new Promise((resolve) => setTimeout(resolve, 0))
    expect(document.activeElement).toBe(run.element)
  })

  it('无参数流水线直接使用项目默认分支与参数默认值运行', async () => {
    let definitionCalls = 0
    let triggerCalls = 0
    let triggerBody: unknown = null
    server.use(
      http.get('/api/v1/projects/demo/pipelines/success', async () => {
        definitionCalls += 1
        await new Promise((resolve) => setTimeout(resolve, 40))
        return HttpResponse.json({
          definition: { name: 'success', parameters: [], stages: [] },
          revision: 1,
          operator: 'admin',
          updated_at: 1,
        })
      }),
      http.post('/api/v1/projects/demo/pipelines/success/builds', async ({ request }) => {
        triggerCalls += 1
        triggerBody = await request.json()
        return HttpResponse.json({ number: 8, build_id: 8, attempt: 1, status: 'queued' }, { status: 202 })
      }),
    )
    await router.push('/projects/demo/pipelines')
    await vi.waitFor(() => expect(wrapper.find('[data-testid="workspace-pipeline-success"]').exists()).toBe(true))

    const run = wrapper.get('[data-testid="workspace-pipeline-success"]')
      .findAll('button').find((button) => button.text().trim() === '运行')
    run!.element.click()
    run!.element.click()

    await vi.waitFor(() => expect(triggerBody).toEqual({ params: {}, branch: 'main' }))
    expect(definitionCalls).toBe(1)
    expect(triggerCalls).toBe(1)
    expect(document.querySelector('.n-modal')).toBeNull()
  })

  it('失败流水线的行内主动作是运行，从失败任务重跑只在可点击的更多菜单中', async () => {
    let rerunCalls = 0
    let rerunBody: unknown = null
    server.use(
      http.post('/api/v1/projects/demo/pipelines/fail/builds/3/rerun', async ({ request }) => {
        rerunCalls += 1
        rerunBody = await request.json()
        await new Promise((resolve) => setTimeout(resolve, 40))
        return HttpResponse.json({ number: 3, build_id: 3, attempt: 2, status: 'queued' }, { status: 202 })
      }),
    )
    await router.push('/projects/demo/pipelines')
    await vi.waitFor(() => expect(wrapper.find('[data-testid="workspace-pipeline-fail"]').exists()).toBe(true))

    const row = wrapper.get('[data-testid="workspace-pipeline-fail"]')
    const labels = row.findAll('button').map((button) => button.text().trim())
    expect(labels).toContain('运行')
    expect(labels).not.toContain('从失败任务重跑')

    const more = row.findAll('button').find((button) => button.text().trim() === '更多')
    expect(more).toBeDefined()
    await more!.trigger('click')
    await vi.waitFor(() => expect(document.querySelector('.n-dropdown-menu')).toBeTruthy())
    expect(document.querySelector('.n-dropdown-menu')?.textContent).toContain('从失败任务重跑')
    expect(document.querySelector('.n-dropdown-menu')?.textContent).toContain('编辑流水线')
    expect(router.currentRoute.value.name).toBe('project-pipelines')

    const dropdown = row.findComponent(NDropdown)
    dropdown.vm.$emit('select', 'rerun')
    dropdown.vm.$emit('select', 'rerun')
    await vi.waitFor(() => expect(rerunCalls).toBe(1))
    expect(rerunBody).toEqual({ mode: 'from_failed' })
  })

  it('默认按需关注、运行中、排队中、其余排序，同组按名称排序', async () => {
    await router.push('/projects/demo/pipelines')
    await vi.waitFor(() => expect(wrapper.findAll('[data-testid^="workspace-pipeline-"]')).toHaveLength(7))

    expect(wrapper.findAll('[data-testid^="workspace-pipeline-"]').map((row) =>
      row.attributes('data-testid')?.replace('workspace-pipeline-', '') ?? '',
    )).toEqual(['fail', 'timeout', 'run', 'queue', 'cancel', 'never', 'success'])
  })

  it('viewer 看不到执行动作，runner 可运行和停止但看不到 admin 新建入口', async () => {
    const mountWithRole = async (effective_role: 'viewer' | 'runner') => {
      server.use(http.get('/api/v1/projects/demo', () => HttpResponse.json({ ...project, effective_role })))
      wrapper.unmount()
      wrapper = mount(WorkspaceWrapper, { attachTo: document.body, global: { plugins: [createPinia(), router, i18n] } })
      await vi.waitFor(() => expect(wrapper.find('[data-testid="workspace-pipeline-run"]').exists()).toBe(true))
    }

    await router.push('/projects/demo/pipelines')
    await mountWithRole('viewer')
    expect(wrapper.find('[data-testid="workspace-new-pipeline"]').exists()).toBe(false)
    expect(wrapper.get('[data-testid="workspace-pipeline-run"] .pipeline-actions').text()).toBe('')
    expect(wrapper.get('[data-testid="workspace-pipeline-success"] .pipeline-actions').text()).toBe('')

    await mountWithRole('runner')
    expect(wrapper.find('[data-testid="workspace-new-pipeline"]').exists()).toBe(false)
    expect(wrapper.get('[data-testid="workspace-pipeline-run"] .pipeline-actions').text()).toContain('停止 #1')
    expect(wrapper.get('[data-testid="workspace-pipeline-success"] .pipeline-actions').text()).toContain('运行')
    const runnerMore = wrapper.get('[data-testid="workspace-pipeline-fail"]')
      .findAll('button').find((button) => button.text().trim() === '更多')
    await runnerMore!.trigger('click')
    await vi.waitFor(() => expect(document.querySelector('.n-dropdown-menu')).toBeTruthy())
    expect(document.querySelector('.n-dropdown-menu')?.textContent).toContain('从失败任务重跑')
    expect(document.querySelector('.n-dropdown-menu')?.textContent).not.toContain('编辑流水线')
  })

  it('停止动作明确构建号并确认后才提交，且不会触发行导航', async () => {
    let cancelCalls = 0
    server.use(
      http.post('/api/v1/projects/demo/pipelines/run/builds/1/cancel', () => {
        cancelCalls += 1
        return new Promise((resolve) => setTimeout(() => resolve(HttpResponse.json({ number: 1, build_id: 1, attempt: 1, status: 'cancelled' }, { status: 202 })), 40))
      }),
    )
    await router.push('/projects/demo/pipelines')
    await vi.waitFor(() => expect(wrapper.find('[data-testid="workspace-pipeline-run"]').exists()).toBe(true))

    const row = wrapper.get('[data-testid="workspace-pipeline-run"]')
    const stop = row.findAll('button').find((button) => button.text().trim() === '停止 #1')
    expect(stop).toBeDefined()
    await stop!.trigger('click')
    await vi.waitFor(() => expect(document.querySelector('.n-popconfirm')).toBeTruthy())
    expect(document.querySelector('.n-popconfirm')?.textContent).toContain('确认停止构建 #1')
    expect(cancelCalls).toBe(0)

    const confirm = [...document.querySelectorAll('.n-popconfirm button')]
      .find((button) => button.textContent?.trim() === '停止') as HTMLButtonElement
    confirm.click()
    confirm.click()
    await vi.waitFor(() => expect(cancelCalls).toBe(1))
    expect(router.currentRoute.value.name).toBe('project-pipelines')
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
    expect(wrapper.get('[data-testid="overview-latest-execution"]').text()).toContain('暂无执行')
    expect(wrapper.find('[data-testid="project-summary"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="workspace-new-pipeline"]').exists()).toBe(true)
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
    expect(wrapper.find('[data-testid="workspace-new-pipeline"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="project-settings"]').exists()).toBe(false)

    await wrapper.get('[data-testid="project-workspace-retry"]').trigger('click')
    await vi.waitFor(() => expect(wrapper.find('[data-testid="workspace-project-title"]').text()).toBe('demo'))
    expect(wrapper.find('[data-testid="workspace-new-pipeline"]').exists()).toBe(true)
  })
})
