import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { mount, type VueWrapper } from '@vue/test-utils'
import { createMemoryHistory, createRouter, type Router } from 'vue-router'
import { createPinia, setActivePinia } from 'pinia'
import { http, HttpResponse } from 'msw'

import ProjectWorkspaceSettings from '@/views/ProjectWorkspaceSettings.vue'
import type { ProjectDetailResponse } from '@/api/types'
import { i18n, setLocale } from '@/i18n'
import { server } from '@/mocks/node'
import { useAuthStore } from '@/stores/auth'

const project = (effective_role: ProjectDetailResponse['effective_role'] = 'admin'): ProjectDetailResponse => ({
  id: 1,
  name: 'demo',
  scm_type: 'git',
  scm_url: 'https://github.com/acme/demo.git',
  default_branch: 'main',
  created_at: 1,
  updated_at: 2,
  pipeline_count: 0,
  effective_role,
})

describe('ProjectWorkspaceSettings 项目设置任务空间（#152）', () => {
  let router: Router
  let wrapper: VueWrapper

  beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
  afterAll(() => server.close())

  beforeEach(async () => {
    setLocale('zh-CN')
    setActivePinia(createPinia())
    useAuthStore().clear()
    router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/projects', name: 'projects', component: { template: '<div />' } },
      ],
    })
    await router.push('/projects')
    await router.isReady()
  })

  afterEach(() => {
    wrapper?.unmount()
    server.resetHandlers()
    document.body.innerHTML = ''
  })

  function mountSettings(role: ProjectDetailResponse['effective_role'] = 'admin'): VueWrapper {
    wrapper = mount(ProjectWorkspaceSettings, {
      props: { project: project(role) },
      global: { plugins: [router, i18n] },
      attachTo: document.body,
    })
    return wrapper
  }

  it.each(['viewer', 'runner'] as const)('%s 只能查看基本信息', async (role) => {
    mountSettings(role)

    expect(wrapper.find('[data-testid="settings-basic"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="settings-members"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="settings-credentials"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="settings-danger"]').exists()).toBe(false)
    expect(wrapper.findComponent({ name: 'NButton' }).exists()).toBe(false)
  })

  it('项目 admin 可管理成员和 SCM 凭据，但看不到全局危险操作', async () => {
    mountSettings('admin')

    await vi.waitFor(() => expect(wrapper.find('[data-testid="settings-members"]').exists()).toBe(true))
    expect(wrapper.find('[data-testid="settings-credentials"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="settings-danger"]').exists()).toBe(false)
  })

  it('全局 admin 看到独立危险区，删除仍需要二次确认', async () => {
    useAuthStore().setAuthed({ username: 'admin', isAdmin: true })
    mountSettings('admin')

    expect(wrapper.find('[data-testid="settings-danger"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="settings-danger"] button').text()).toContain('删除项目')
  })

  it('成员列表和用户目录独立加载：目录失败不清空成员，并提供目录重试', async () => {
    let directoryReads = 0
    server.use(
      http.get('/api/v1/projects/demo/members', () => HttpResponse.json([
        { user_id: 2, username: 'alice', role: 'admin' },
      ])),
      http.get('/api/v1/users/directory', () => {
        directoryReads += 1
        return directoryReads === 1
          ? HttpResponse.json({ code: 'INTERNAL', message: '目录暂不可用' }, { status: 500 })
          : HttpResponse.json([{ id: 2, username: 'alice' }, { id: 3, username: 'bob' }])
      }),
    )
    mountSettings('admin')

    await vi.waitFor(() => expect(wrapper.find('.member-row').text()).toContain('alice'))
    expect(wrapper.find('[data-testid="settings-directory-error"]').text()).toContain('目录暂不可用')
    expect(wrapper.find('[data-testid="settings-members-save"]').exists()).toBe(false)

    await wrapper.get('[data-testid="settings-directory-retry"]').trigger('click')
    await vi.waitFor(() => expect(directoryReads).toBe(2))
    await vi.waitFor(() => expect(wrapper.find('[data-testid="settings-directory-error"]').exists()).toBe(false))
    expect(wrapper.find('[data-testid="settings-members-save"]').exists()).toBe(true)
  })

  it('基本信息独立保存，成功提示保留且凭据仍不回读', async () => {
    let patchBody: unknown
    server.use(
      http.patch('/api/v1/projects/demo', async ({ request }) => {
        patchBody = await request.json()
        return HttpResponse.json({ ...project('admin'), scm_url: 'https://example.com/new.git', default_branch: 'develop' })
      }),
    )
    mountSettings('admin')

    await wrapper.get('[data-testid="settings-basic-edit"]').trigger('click')
    await wrapper.get('.n-input[name="settings-scm-url"] input').setValue('https://example.com/new.git')
    await wrapper.get('.n-input[name="settings-default-branch"] input').setValue('develop')
    await wrapper.get('[data-testid="settings-basic-save"]').trigger('click')

    await vi.waitFor(() => expect(patchBody).toEqual({ scm_url: 'https://example.com/new.git', default_branch: 'develop' }))
    expect(wrapper.find('[data-testid="settings-basic"]').text()).toContain('已保存')
    expect(wrapper.find('[data-testid="settings-credentials"] input[type="password"]').exists()).toBe(true)
  })
})
