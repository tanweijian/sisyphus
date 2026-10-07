import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { mount, type VueWrapper } from '@vue/test-utils'
import { http, HttpResponse } from 'msw'
import { runtimeDefaults } from '@/api/runtimePolicy'
import InstanceSettingsView from '@/views/InstanceSettingsView.vue'
import { instanceSettingsApi } from '@/api/client'
import { i18n, setLocale } from '@/i18n'
import { server } from '@/mocks/node'

const defaults = { registration_enabled: false, metrics_auth: true }
const enabled = { registration_enabled: true, metrics_auth: false }
const path = '/api/v1/config/instance'

describe('实例设置：保存、当前生效和刷新后的重启状态', () => {
  let wrapper: VueWrapper | undefined
  let putRequest: Request | undefined
  beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
  beforeEach(async () => {
    setLocale('zh-CN')
    await instanceSettingsApi.put({ ...defaults, runtime: { ...runtimeDefaults } })
    putRequest = undefined
    server.events.on('request:start', ({ request }) => {
      if (request.method === 'PUT' && new URL(request.url).pathname === path) putRequest = request.clone()
    })
  })
  afterEach(() => { wrapper?.unmount(); server.resetHandlers(); server.events.removeAllListeners() })
  afterAll(() => server.close())
  const open = () => { wrapper = mount(InstanceSettingsView, { global: { plugins: [i18n] } }); return wrapper }
  const ready = async (w: VueWrapper) => { await vi.waitFor(() => expect(w.find('form').exists()).toBe(true)) }

  it('保存两项开关，展示当前与已保存值；重新打开仍显示待重启', async () => {
    let w = open()
    await ready(w)
    expect(w.text()).toContain('用户自注册')
    expect(w.text()).toContain('当前生效')
    await w.get('input[name="registration_enabled"]').setValue(true)
    await w.get('input[name="metrics_auth"]').setValue(false)
    await w.get('form').trigger('submit')
    await vi.waitFor(() => expect(w.find('[data-testid="restart-required"]').exists()).toBe(true))
    expect(await putRequest!.json()).toEqual(enabled)
    expect(w.get('[data-testid="restart-required"]').text()).toContain('重启')
    expect(w.get('[data-testid="effective-registration_enabled"]').text()).toBe('关闭')
    expect(w.get('[data-testid="effective-metrics_auth"]').text()).toBe('开启')
    w.unmount()
    w = open()
    await ready(w)
    expect((w.get('input[name="registration_enabled"]').element as HTMLInputElement).checked).toBe(true)
    expect(w.findAll('[data-testid="setting-pending"]')).toHaveLength(2)
    expect(w.find('[data-testid="restart-required"]').exists()).toBe(true)
  })

  it('独立保存六项产物传输参数，保持当前生效值并在刷新后展示待重启', async () => {
    const effective = { single_file_limit: 10737418240, task_limit: 21474836480, multipart_threshold: 104857600, multipart_part_size: 67108864, copy_object_limit: 5368709120, copy_part_size: 536870912 }
    let saved = { ...effective }
    let submitted: unknown
    const response = () => {
      const pending_restart = (Object.keys(effective) as (keyof typeof effective)[]).filter(field => saved[field] !== effective[field])
      return { saved, effective, pending_restart, restart_required: pending_restart.length > 0 }
    }
    server.use(
      http.get('/api/v1/config/artifact-transfer', () => HttpResponse.json(response())),
      http.put('/api/v1/config/artifact-transfer', async ({ request }) => {
        submitted = await request.json()
        saved = submitted as typeof effective
        return HttpResponse.json(response())
      }),
    )
    const w = open()
    await ready(w)
    await vi.waitFor(() => expect(w.find('[data-testid="artifact-transfer-settings"] form').exists()).toBe(true))
    const form = w.get('[data-testid="artifact-transfer-settings"]')
    for (const [field, value] of Object.entries(effective)) expect((form.get(`input[name="${field}"]`).element as HTMLInputElement).value).toBe(String(value))
    await form.get('input[name="single_file_limit"]').setValue(1048576)
    await form.get('input[name="multipart_threshold"]').setValue(5242880)
    await form.get('form').trigger('submit')
    await vi.waitFor(() => expect(form.text()).toContain('设置已保存。'))
    expect(submitted).toEqual({ ...effective, single_file_limit: 1048576, multipart_threshold: 5242880 })
    expect(form.get('[data-testid="artifact-effective-single_file_limit"]').text()).toContain('10737418240')
    expect(form.findAll('[data-testid="artifact-pending"]')).toHaveLength(2)
    await form.get('[data-testid="artifact-refresh"]').trigger('click')
    await vi.waitFor(() => expect(form.find('[data-testid="artifact-restart-required"]').exists()).toBe(true))
    await vi.waitFor(() => expect(form.get('[data-testid="artifact-refresh"]').attributes('disabled')).toBeUndefined())
    expect((w.get('input[name="registration_enabled"]').element as HTMLInputElement).checked).toBe(false)
    server.use(http.get('/api/v1/config/artifact-transfer', () => HttpResponse.json({ saved, effective: saved, pending_restart: [], restart_required: false })))
    await form.get('[data-testid="artifact-refresh"]').trigger('click')
    await vi.waitFor(() => expect(form.find('[data-testid="artifact-restart-required"]').exists()).toBe(false))
    expect(form.get('[data-testid="artifact-effective-single_file_limit"]').text()).toContain('1048576')
  })

  it('产物设置保存失败保留输入；非法组合在提交前提示', async () => {
    let submits = 0
    server.use(http.put('/api/v1/config/artifact-transfer', () => {
      submits++
      return HttpResponse.json({ code: 'INTERNAL', message: '产物设置保存失败' }, { status: 500 })
    }))
    const w = open()
    await vi.waitFor(() => expect(w.find('[data-testid="artifact-transfer-settings"] form').exists()).toBe(true))
    const form = w.get('[data-testid="artifact-transfer-settings"]')
    await form.get('input[name="single_file_limit"]').setValue(5)
    await form.get('input[name="task_limit"]').setValue(4)
    await form.get('form').trigger('submit')
    expect(form.text()).toContain('单文件限额不得大于单任务发布限额')
    expect(submits).toBe(0)
    await form.get('input[name="task_limit"]').setValue(6)
    await form.get('form').trigger('submit')
    await vi.waitFor(() => expect(form.text()).toContain('产物设置保存失败'))
    expect((form.get('input[name="single_file_limit"]').element as HTMLInputElement).value).toBe('5')
    expect(form.text()).not.toContain('设置已保存。')
    expect(form.get('[data-testid="artifact-effective-single_file_limit"]').text()).toContain('10737418240')
  })

  it.each([
    [422, 'VALIDATION_FAILED'],
    [403, 'CSRF_REJECTED'],
  ])('失败保存 %s 保留输入和已保存状态，不宣称更新成功', async (status, code) => {
    server.use(http.put(path, () => HttpResponse.json({ code, message: '配置保存失败' }, { status })))
    const w = open()
    await ready(w)
    await w.get('input[name="registration_enabled"]').setValue(true)
    await w.get('form').trigger('submit')
    await vi.waitFor(() => expect(w.text()).toContain('配置保存失败'))
    expect(w.text()).not.toContain('设置已保存。')
    expect((w.get('input[name="registration_enabled"]').element as HTMLInputElement).checked).toBe(true)
    expect(w.get('[data-testid="effective-registration_enabled"]').text()).toBe('关闭')
    expect(w.find('[data-testid="restart-required"]').exists()).toBe(false)
  })

  it('加载失败后可重试，重启生效后无差异提示', async () => {
    server.use(http.get(path, () => HttpResponse.json({ saved: { ...enabled, runtime: { ...runtimeDefaults } }, effective: { ...enabled, runtime: { ...runtimeDefaults } }, pending_restart: [], restart_required: false })))
    server.use(http.get(path, () => HttpResponse.json({ code: 'INTERNAL', message: '读取失败' }, { status: 500 }), { once: true }))
    const w = open()
    await vi.waitFor(() => expect(w.text()).toContain('读取失败'))
    await w.get('button').trigger('click')
    await ready(w)
    expect(w.text()).toContain('已保存设置全部生效')
    expect(w.findAll('[data-testid="setting-pending"]')).toHaveLength(0)
    expect(w.find('[data-testid="restart-required"]').exists()).toBe(false)
  })

  it('非全局管理员显示权限提示且无法编辑', async () => {
    server.use(http.get(path, () => HttpResponse.json({ code: 'FORBIDDEN', message: '非全局管理员' }, { status: 403 })))
    const w = open()
    await vi.waitFor(() => expect(w.text()).toContain('仅全局管理员'))
    expect(w.find('form').exists()).toBe(false)
  })

  it('独立保存运行策略，展示当前和待重启值；无效时长不发请求', async () => {
    const w = open()
    await ready(w)
    await w.get('input[name="orphan_grace_minutes"]').setValue('0')
    await w.get('input[name="poll_interval_minutes"]').setValue('13')
    await w.get('input[name="retention_days"]').setValue('7')
    await w.get('input[name="log_retention_days"]').setValue('14')
    await w.get('[data-testid="runtime-settings"]').trigger('submit')
    await vi.waitFor(() => expect(w.find('[data-testid="restart-required"]').exists()).toBe(true))
    expect(await putRequest!.json()).toEqual({ runtime: {
      orphan_grace_minutes: 0, poll_interval_minutes: 13, retention_days: 7, log_retention_days: 14,
    } })
    expect(w.get('[data-testid="effective-retention_days"]').text()).toBe('30')
    expect(w.get('[data-testid="effective-log_retention_days"]').text()).toBe('30')
    expect(w.findAll('[data-testid="setting-pending"]')).toHaveLength(4)
    putRequest = undefined
    await w.get('input[name="retention_days"]').setValue('0')
    await w.get('[data-testid="runtime-settings"]').trigger('submit')
    expect(w.text()).toContain('有效范围')
    expect(putRequest).toBeUndefined()
  })

  it('管理员可查看未配置的 SMTP，并在实例设置页保存立即生效的邮件设置', async () => {
    const w = open()
    await ready(w)
    await vi.waitFor(() => expect(w.find('[data-testid="smtp-settings"]').exists()).toBe(true))
    expect(w.get('[data-testid="smtp-settings"]').text()).toContain('未配置')
    await w.get('input[name="smtp_host"]').setValue('smtp.example.com')
    await w.get('input[name="smtp_from_address"]').setValue('ci@example.com')
    await w.get('input[name="smtp_password"]').setValue('smtp-web-secret')
    await w.get('[data-testid="smtp-settings"]').trigger('submit')
    await vi.waitFor(() => expect(w.text()).toContain('SMTP 设置已保存并立即生效'))
    expect((w.get('input[name="smtp_password"]').element as HTMLInputElement).value).toBe('')
    expect(w.get('[data-testid="smtp-settings"]').text()).toContain('已配置密码')
    expect(w.find('[data-testid="restart-required"]').exists()).toBe(false)
  })
})
