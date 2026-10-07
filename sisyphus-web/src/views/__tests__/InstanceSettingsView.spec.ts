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
