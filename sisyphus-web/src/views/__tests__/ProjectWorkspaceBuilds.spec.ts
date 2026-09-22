import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { mount, type VueWrapper } from '@vue/test-utils'
import { createMemoryHistory, createRouter, type Router } from 'vue-router'
import { NSelect } from 'naive-ui'

import type { ProjectDetailResponse } from '@/api/types'
import { i18n, setLocale } from '@/i18n'
import ProjectWorkspaceBuilds from '@/views/ProjectWorkspaceBuilds.vue'

function jsonResponse(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: new Headers({ 'Content-Type': 'application/json' }),
  })
}

const project: ProjectDetailResponse = {
  id: 1,
  name: 'demo',
  scm_type: 'git',
  scm_url: 'https://github.com/acme/demo.git',
  default_branch: 'main',
  created_at: 1,
  updated_at: 2,
  pipeline_count: 3,
  effective_role: 'viewer',
}

function build(overrides: Record<string, unknown> = {}) {
  return {
    number: 7,
    pipeline_name: 'release',
    status: 'succeeded',
    trigger: 'manual',
    trigger_by: 'alice',
    attempt: 1,
    started_at: 1_700_000_000_000,
    finished_at: 1_700_000_010_000,
    cancelled_at: null,
    updated_at: 1_700_000_010_000,
    ...overrides,
  }
}

describe('ProjectWorkspaceBuilds 项目构建任务空间（#151）', () => {
  let router: Router
  let wrapper: VueWrapper
  const fetchMock = vi.fn()

  function mountView(extraProps: { refreshToken?: number } = {}): VueWrapper {
    wrapper = mount(ProjectWorkspaceBuilds, {
      attachTo: document.body,
      props: { project, ...extraProps },
      global: { plugins: [router, i18n] },
    })
    return wrapper
  }

  type ResponseHandler = (url: string) => Response | Promise<Response>

  function mockApi(
    builds: ResponseHandler,
    pipelines: ResponseHandler = () => jsonResponse(200, { items: [], total: 0 }),
  ): void {
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      const url = String(input)
      if (url === '/api/v1/pipelines') return pipelines(url)
      if (url.startsWith('/api/v1/projects/demo/builds?')) return builds(url)
      throw new Error(`unexpected request: ${url}`)
    })
  }

  beforeEach(async () => {
    setLocale('zh-CN')
    router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/projects/:name/builds', name: 'project-builds', component: { template: '<div />' } },
        { path: '/projects/:name/pipelines/:pipeline/builds/:number', name: 'build-detail', component: { template: '<div />' } },
      ],
    })
    await router.push('/projects/demo/builds')
    await router.isReady()
    globalThis.fetch = fetchMock
    fetchMock.mockReset()
  })

  afterEach(() => {
    wrapper?.unmount()
    document.body.innerHTML = ''
    vi.restoreAllMocks()
  })

  it('首载显示骨架；服务端次序原样呈现跨 Pipeline 同号、排队态与旧号重跑，行进入既有详情', async () => {
    let releaseBuilds!: (response: Response) => void
    const buildsResponse = new Promise<Response>((resolve) => { releaseBuilds = resolve })
    mockApi(
      () => buildsResponse,
      () => jsonResponse(200, {
        items: ['release', 'verify', 'nightly'].map((pipeline) => ({ project: 'demo', pipeline, updated_at: 1 })),
        total: 3,
      }),
    )

    mountView()

    expect(wrapper.find('[data-testid="project-builds-skeleton"]').exists()).toBe(true)

    releaseBuilds(jsonResponse(200, {
      items: [
        build({ pipeline_name: 'verify', number: 7, status: 'queued', started_at: null, finished_at: null, updated_at: 5000 }),
        build({ pipeline_name: 'release', number: 7, attempt: 2, updated_at: 5000 }),
        build({ pipeline_name: 'release', number: 9, updated_at: 4500 }),
        build({ pipeline_name: 'nightly', number: 2, updated_at: 4000 }),
      ],
      total: 4,
      page: 1,
      limit: 20,
    }))

    await vi.waitFor(() => expect(wrapper.findAll('.build-row')).toHaveLength(4))
    expect(wrapper.findAll('.build-row').map((row) => row.attributes('data-testid'))).toEqual([
      'project-build-row-verify-7',
      'project-build-row-release-7',
      'project-build-row-release-9',
      'project-build-row-nightly-2',
    ])
    expect(wrapper.text()).toContain('排队中')
    expect(wrapper.get('.build-head').text()).toContain('构建号')
    expect(wrapper.get('.build-head').text()).not.toContain('Attempt')
    expect(wrapper.get('[data-testid="project-build-row-verify-7"] .build-number').text()).toBe('#7')
    expect(wrapper.get('[data-testid="project-build-row-release-7"]').text()).toContain('2')

    await wrapper.get('[data-testid="project-build-row-verify-7"]').trigger('click')
    await vi.waitFor(() => expect(router.currentRoute.value).toMatchObject({
      name: 'build-detail',
      params: { name: 'demo', pipeline: 'verify', number: '7' },
    }))
  })

  it('从查询参数恢复 Pipeline、状态和页码，并随浏览器导航重新发起服务端分页', async () => {
    await router.replace('/projects/demo/builds?pipeline=release&status=failed&page=2')
    let releaseOldRequest!: (response: Response) => void
    const oldRequest = new Promise<Response>((resolve) => { releaseOldRequest = resolve })
    mockApi(
      (url) => {
        if (url.includes('pipeline=release')) return oldRequest
        return jsonResponse(200, {
          items: [build({ pipeline_name: 'nightly' })],
          total: 45,
          page: Number(new URL(url, 'http://test').searchParams.get('page')),
          limit: 20,
        })
      },
      () => jsonResponse(200, {
          items: ['release', 'nightly'].map((pipeline) => ({ project: 'demo', pipeline, updated_at: 1 })),
          total: 2,
      }),
    )

    mountView()

    await vi.waitFor(() => expect(fetchMock).toHaveBeenCalledWith(
      '/api/v1/projects/demo/builds?page=2&limit=20&pipeline=release&status=failed',
      expect.objectContaining({ method: 'GET' }),
    ))

    await router.replace('/projects/demo/builds?pipeline=nightly&status=queued&page=3')
    await vi.waitFor(() => expect(fetchMock).toHaveBeenCalledWith(
      '/api/v1/projects/demo/builds?page=3&limit=20&pipeline=nightly&status=queued',
      expect.objectContaining({ method: 'GET' }),
    ))
    expect(router.currentRoute.value.query).toEqual({ pipeline: 'nightly', status: 'queued', page: '3' })
    await vi.waitFor(() => expect(wrapper.find('[data-testid="project-build-row-nightly-7"]').exists()).toBe(true))

    releaseOldRequest(jsonResponse(200, {
      items: [build({ pipeline_name: 'release' })],
      total: 45,
      page: 2,
      limit: 20,
    }))
    await new Promise((resolve) => setTimeout(resolve, 0))
    expect(wrapper.find('[data-testid="project-build-row-nightly-7"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="project-build-row-release-7"]').exists()).toBe(false)
  })

  it('选择 Pipeline 和状态会回到第一页，分页继续写入 URL 并请求服务端', async () => {
    mockApi(
      (url) => jsonResponse(200, {
          items: [build({ pipeline_name: url.includes('pipeline=nightly') ? 'nightly' : 'release' })],
          total: 45,
          page: Number(new URL(url, 'http://test').searchParams.get('page')),
          limit: 20,
      }),
      () => jsonResponse(200, {
        items: ['release', 'nightly'].map((pipeline) => ({ project: 'demo', pipeline, updated_at: 1 })),
        total: 2,
      }),
    )

    mountView()
    await vi.waitFor(() => expect(wrapper.findAll('.build-row')).toHaveLength(1))
    await vi.waitFor(() => expect(fetchMock).toHaveBeenCalledWith(
      '/api/v1/pipelines',
      expect.objectContaining({ method: 'GET' }),
    ))
    await new Promise((resolve) => setTimeout(resolve, 0))

    const [pipelineSelect, statusSelect] = wrapper.findAllComponents(NSelect)
    pipelineSelect!.vm.$emit('update:value', 'nightly')
    await vi.waitFor(() => expect(router.currentRoute.value.query).toEqual({ pipeline: 'nightly' }))

    statusSelect!.vm.$emit('update:value', 'failed')
    await vi.waitFor(() => expect(router.currentRoute.value.query).toEqual({ pipeline: 'nightly', status: 'failed' }))

    const pageTwo = wrapper.findAll('.n-pagination-item').find((item) => item.text() === '2')
    expect(pageTwo).toBeTruthy()
    await pageTwo!.trigger('click')
    await vi.waitFor(() => expect(router.currentRoute.value.query).toEqual({ pipeline: 'nightly', status: 'failed', page: '2' }))
    expect(fetchMock).toHaveBeenCalledWith(
      '/api/v1/projects/demo/builds?page=2&limit=20&pipeline=nightly&status=failed',
      expect.objectContaining({ method: 'GET' }),
    )
  })

  it('刷新失败时保留上次构建并明确标记陈旧数据和上次成功更新时间', async () => {
    let buildRequests = 0
    mockApi(() => {
        buildRequests += 1
        if (buildRequests === 1) {
          return jsonResponse(200, {
            items: [build({ pipeline_name: 'release' })],
            total: 1,
            page: 1,
            limit: 20,
          })
        }
        return jsonResponse(503, {
          code: 'UNAVAILABLE',
          message: '构建服务暂时不可用',
        })
    })

    mountView({ refreshToken: 0 })
    await vi.waitFor(() => expect(wrapper.find('[data-testid="project-build-row-release-7"]').exists()).toBe(true))

    await wrapper.setProps({ refreshToken: 1 })
    await vi.waitFor(() => expect(wrapper.find('[data-testid="project-builds-stale"]').exists()).toBe(true))
    expect(wrapper.get('[data-testid="project-builds-stale"]').text()).toContain('部分更新失败')
    expect(wrapper.get('[data-testid="project-builds-stale"]').text()).toContain('构建服务暂时不可用')
    expect(wrapper.get('[data-testid="project-builds-stale"]').text()).toContain('上次成功更新')
    expect(wrapper.find('[data-testid="project-build-row-release-7"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="project-builds-empty"]').exists()).toBe(false)
  })

  it('切换筛选后请求失败时不展示上一筛选条件的数据', async () => {
    mockApi(
      (url) => {
      if (url.includes('pipeline=nightly')) {
          return jsonResponse(503, { code: 'UNAVAILABLE', message: '筛选结果加载失败' })
      }
        return jsonResponse(200, {
          items: [build({ pipeline_name: 'release' })],
          total: 1,
          page: 1,
          limit: 20,
        })
      },
      () => jsonResponse(200, {
        items: ['release', 'nightly'].map((pipeline) => ({ project: 'demo', pipeline, updated_at: 1 })),
        total: 2,
      }),
    )

    mountView()
    await vi.waitFor(() => expect(wrapper.find('[data-testid="project-build-row-release-7"]').exists()).toBe(true))

    wrapper.findAllComponents(NSelect)[0]!.vm.$emit('update:value', 'nightly')
    await vi.waitFor(() => expect(wrapper.find('[data-testid="project-builds-error"]').exists()).toBe(true))
    expect(wrapper.get('[data-testid="project-builds-error"]').text()).toContain('筛选结果加载失败')
    expect(wrapper.find('[data-testid="project-build-row-release-7"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="project-builds-stale"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="project-builds-empty"]').exists()).toBe(false)
  })

  it('Pipeline 筛选元数据失败时列表仍可用且错误可见', async () => {
    mockApi(
      () => jsonResponse(200, {
          items: [build({ pipeline_name: 'release' })],
          total: 1,
          page: 1,
          limit: 20,
      }),
      () => jsonResponse(403, { code: 'FORBIDDEN', message: '没有读取 Pipeline 的权限' }),
    )

    mountView()

    await vi.waitFor(() => expect(wrapper.find('[data-testid="project-build-pipelines-error"]').exists()).toBe(true))
    expect(wrapper.get('[data-testid="project-build-pipelines-error"]').text()).toContain('没有读取 Pipeline 的权限')
    expect(wrapper.find('[data-testid="project-build-row-release-7"]').exists()).toBe(true)
  })

  it('服务端返回空列表时显示真实空态', async () => {
    mockApi(() => jsonResponse(200, { items: [], total: 0, page: 1, limit: 20 }))

    mountView()

    await vi.waitFor(() => expect(wrapper.find('[data-testid="project-builds-empty"]').exists()).toBe(true))
    expect(wrapper.find('[role="alert"]').exists()).toBe(false)
  })

  it.each([
    [500, 'INTERNAL', '构建列表加载失败'],
    [403, 'FORBIDDEN', '没有查看项目构建的权限'],
  ])('首载 HTTP %i 显示错误而不是伪装为空态', async (status, code, message) => {
    mockApi(() => jsonResponse(status, { code, message }))

    mountView()

    await vi.waitFor(() => expect(wrapper.find('[data-testid="project-builds-error"]').exists()).toBe(true))
    expect(wrapper.get('[data-testid="project-builds-error"]').text()).toContain(message)
    expect(wrapper.find('[data-testid="project-builds-empty"]').exists()).toBe(false)
  })
})
