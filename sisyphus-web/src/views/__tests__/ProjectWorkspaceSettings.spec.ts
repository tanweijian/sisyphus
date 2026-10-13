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
import { selectNextOption } from '@/test/selectOption'
import { NMessageProvider } from 'naive-ui'
import { defineComponent, h } from 'vue'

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
    vi.restoreAllMocks()
    document.body.innerHTML = ''
  })

  function mountSettings(role: ProjectDetailResponse['effective_role'] = 'admin'): VueWrapper {
    const Host = defineComponent({ setup: () => () => h(NMessageProvider, () => h(ProjectWorkspaceSettings, { project: project(role) })) })
    wrapper = mount(Host, {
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

  it('添加与移除成员保存整组权限，保留其余成员', async () => {
    const assignments: unknown[] = []
    server.use(
      http.get('/api/v1/projects/demo/members', () => HttpResponse.json([
        { user_id: 2, username: 'alice', role: 'admin' }, { user_id: 3, username: 'bob', role: 'viewer' },
      ])),
      http.get('/api/v1/users/directory', () => HttpResponse.json([
        { id: 2, username: 'alice' }, { id: 3, username: 'bob' }, { id: 4, username: 'carol' },
      ])),
      http.put('/api/v1/projects/demo/members', async ({ request }) => {
        const body = await request.json()
        assignments.push(body)
        return HttpResponse.json(body)
      }),
    )
    mountSettings()
    await vi.waitFor(() => expect(wrapper.find('[data-testid="settings-member-bob"]').exists()).toBe(true))
    // Carol is the only directory user who is not already a member.
    await selectNextOption(wrapper, '[data-testid="settings-member-add"]')
    await wrapper.get('[data-testid="settings-members-save"]').trigger('click')
    await vi.waitFor(() => expect(assignments).toEqual([[
      { username: 'alice', role: 'admin' }, { username: 'bob', role: 'viewer' }, { username: 'carol', role: 'viewer' },
    ]]))
    await vi.waitFor(() => expect(wrapper.find('[data-testid="settings-member-carol"]').exists()).toBe(true))
    await wrapper.get('[data-testid="settings-member-remove-bob"]').trigger('click')
    await wrapper.get('[data-testid="settings-members-save"]').trigger('click')
    await vi.waitFor(() => expect(assignments[1]).toEqual([
      { username: 'alice', role: 'admin' }, { username: 'carol', role: 'viewer' },
    ]))
    expect(wrapper.text()).toContain('成员已保存')
  })

  it('保存后不回显 SCM 密码；空表单清除凭据，连接测试展示 head', async () => {
    const credentials: unknown[] = []
    server.use(
      http.put('/api/v1/projects/demo/scm-credential', async ({ request }) => {
        credentials.push(await request.json())
        return new HttpResponse(null, { status: 204 })
      }),
      http.post('/api/v1/projects/demo/test-connection', () => HttpResponse.json({ head: 'deadbeefcafe' })),
    )
    mountSettings()
    await wrapper.get('.n-input[name="settings-credential-username"] input').setValue('alice')
    await wrapper.get('.n-input[name="settings-credential-password"] input').setValue('secret')
    await wrapper.get('[data-testid="settings-credential-save"]').trigger('click')
    await vi.waitFor(() => expect(wrapper.get('[data-testid="settings-credentials"]').text()).toContain('凭据已保存'))
    expect(credentials).toEqual([{ username: 'alice', password: 'secret' }])
    expect((wrapper.get('input[type="password"]').element as HTMLInputElement).value).toBe('')
    await wrapper.get('[data-testid="settings-credential-save"]').trigger('click')
    await vi.waitFor(() => expect(wrapper.get('[data-testid="settings-credentials"]').text()).toContain('凭据已清除'))
    expect(credentials[1]).toEqual({ username: null, password: null })
    await wrapper.get('[data-testid="settings-credential-test"]').trigger('click')
    await vi.waitFor(() => expect(wrapper.get('[data-testid="settings-credentials"]').text()).toContain('deadbeefcafe'))
  })

  it.each([false, true])('删除确认保护：拒绝=%s 时保留项目并展示原因，成功返回项目库', async (rejected) => {
    let deletes = 0
    useAuthStore().setAuthed({ username: 'admin', isAdmin: true })
    server.use(http.delete('/api/v1/projects/demo', () => {
      ++deletes
      return rejected
        ? HttpResponse.json({ code: 'CONFLICT', message: '仍有运行中的构建' }, { status: 409 })
        : HttpResponse.json({ id: 71, project_name: 'demo', state: 'queued' }, { status: 202 })
    }))
    mountSettings()
    await wrapper.get('[data-testid="settings-delete"]').trigger('click')
    await vi.waitFor(() => expect(document.querySelector('.n-popconfirm__action')).toBeTruthy())
    expect(document.querySelector('.n-popconfirm')?.textContent).toContain('demo')
    ;(document.querySelector('.n-popconfirm__action button') as HTMLElement).click()
    expect(deletes).toBe(0)
    await vi.waitFor(() => expect(document.querySelector('.n-popconfirm__action')).toBeNull())
    await wrapper.get('[data-testid="settings-delete"]').trigger('click')
    await vi.waitFor(() => expect(document.querySelector('.n-popconfirm__action')).toBeTruthy())
    ;(Array.from(document.querySelectorAll('.n-popconfirm__action button')).at(-1) as HTMLElement).click()
    await vi.waitFor(() => expect(deletes).toBe(1))
    if (rejected) {
      await vi.waitFor(() => expect(wrapper.get('[data-testid="settings-danger"]').text()).toContain('仍有运行中的构建'))
      expect(wrapper.find('[data-testid="settings-basic"]').exists()).toBe(true)
    } else {
      await vi.waitFor(() => expect(router.currentRoute.value.name).toBe('projects'))
      expect(router.currentRoute.value.query.deletion).toBe('71')
      expect(document.querySelector('.n-message')?.textContent).toContain('项目已冻结')
    }
  })
})
