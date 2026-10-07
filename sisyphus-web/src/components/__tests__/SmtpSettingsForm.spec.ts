import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { mount, type VueWrapper } from '@vue/test-utils'
import { http, HttpResponse } from 'msw'
import SmtpSettingsForm from '@/components/SmtpSettingsForm.vue'
import { smtpConfigApi, instanceSettingsApi } from '@/api/client'
import { i18n, setLocale } from '@/i18n'
import { server } from '@/mocks/node'

const path = '/api/v1/config/smtp'
const configured = { host: 'smtp.example.com', port: 587, tls: 'starttls' as const, from_address: 'ci@example.com', username: 'mailer' }

describe('SMTP 设置：只写凭据、立即生效和失败恢复', () => {
  let wrapper: VueWrapper | undefined
  let input: Record<string, unknown> | undefined
  beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
  beforeEach(async () => {
    setLocale('zh-CN')
    await smtpConfigApi.put({ ...configured, password: 'existing-smtp-secret' })
    input = undefined
    server.events.on('request:start', async ({ request }) => {
      if (request.method === 'PUT' && new URL(request.url).pathname === path) input = await request.clone().json()
    })
  })
  afterEach(() => { wrapper?.unmount(); server.resetHandlers(); server.events.removeAllListeners() })
  afterAll(() => server.close())
  async function open() {
    wrapper = mount(SmtpSettingsForm, { global: { plugins: [i18n] } })
    await vi.waitFor(() => expect(wrapper!.find('form').exists()).toBe(true))
    return wrapper
  }
  it('非机密修改省略密码，替换与清除采用明确合同，SMTP 保存不改变待重启项', async () => {
    await instanceSettingsApi.put({ registration_enabled: true, metrics_auth: false })
    const pending = await instanceSettingsApi.get()
    const w = await open()
    expect((w.get('input[name="smtp_password"]').element as HTMLInputElement).value).toBe('')
    expect(w.text()).not.toContain('existing-smtp-secret')
    await w.get('input[name="smtp_host"]').setValue('smtp.latest.example')
    await w.get('form').trigger('submit')
    await vi.waitFor(() => expect(w.text()).toContain('SMTP 设置已保存并立即生效'))
    expect(input).toEqual({ ...configured, host: 'smtp.latest.example' })
    expect((await smtpConfigApi.get()).config?.password_set).toBe(true)
    expect(await instanceSettingsApi.get()).toEqual(pending)

    await w.get('input[name="smtp_password"]').setValue('replacement-smtp-secret')
    await w.get('form').trigger('submit')
    await vi.waitFor(() => expect(input?.password).toBe('replacement-smtp-secret'))
    await vi.waitFor(() => expect((w.get('input[name="smtp_password"]').element as HTMLInputElement).value).toBe(''))
    await w.get('input[name="smtp_clear_password"]').setValue(true)
    expect((w.get('input[name="smtp_password"]').element as HTMLInputElement).disabled).toBe(true)
    await w.get('form').trigger('submit')
    await vi.waitFor(() => expect(w.text()).toContain('未配置密码'))
    expect(input?.password).toBe('')
    expect((await smtpConfigApi.get()).config?.password_set).toBe(false)
    expect(await instanceSettingsApi.get()).toEqual(pending)
  })
  it.each([[422, 'VALIDATION_FAILED'], [403, 'CSRF_REJECTED']])('失败保存 %s 保留输入和密码状态，修正后可重试', async (status, code) => {
    server.use(http.put(path, () => HttpResponse.json({ code, message: 'SMTP 保存失败' }, { status }), { once: true }))
    const w = await open()
    await w.get('input[name="smtp_password"]').setValue('retry-smtp-secret')
    await w.get('form').trigger('submit')
    await vi.waitFor(() => expect(w.text()).toContain('SMTP 保存失败'))
    expect(w.text()).not.toContain('已保存并立即生效')
    expect(w.text()).toContain('已配置密码')
    expect((w.get('input[name="smtp_password"]').element as HTMLInputElement).value).toBe('retry-smtp-secret')
    await w.get('form').trigger('submit')
    await vi.waitFor(() => expect(w.text()).toContain('SMTP 设置已保存并立即生效'))
  })
  it('读取失败可重试，权限丢失后停止显示编辑表单', async () => {
    server.use(http.get(path, () => HttpResponse.json({ code: 'INTERNAL', message: 'SMTP 读取失败' }, { status: 500 }), { once: true }))
    wrapper = mount(SmtpSettingsForm, { global: { plugins: [i18n] } })
    await vi.waitFor(() => expect(wrapper!.text()).toContain('SMTP 读取失败'))
    await wrapper.get('button').trigger('click')
    await vi.waitFor(() => expect(wrapper!.find('form').exists()).toBe(true))
    server.use(http.put(path, () => HttpResponse.json({ code: 'FORBIDDEN', message: '权限不足' }, { status: 403 })))
    await wrapper.get('form').trigger('submit')
    await vi.waitFor(() => expect(wrapper!.text()).toContain('仅全局管理员'))
    expect(wrapper.find('form').exists()).toBe(false)
  })
  it('已有显示名称发件地址可保留并提交非机密修改', async () => {
    await smtpConfigApi.put({ ...configured, from_address: 'CI Bot <ci@example.com>' })
    const w = await open()
    await w.get('input[name="smtp_port"]').setValue(465)
    expect((w.get('form').element as HTMLFormElement).checkValidity()).toBe(true)
    await w.get('form').trigger('submit')
    await vi.waitFor(() => expect(w.text()).toContain('SMTP 设置已保存并立即生效'))
    expect(input?.from_address).toBe('CI Bot <ci@example.com>')
    expect(input).not.toHaveProperty('password')
  })
})
