import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest'
import { mount, type VueWrapper } from '@vue/test-utils'
import S3SettingsForm from '@/components/S3SettingsForm.vue'
import { i18n, setLocale } from '@/i18n'
import { server } from '@/mocks/node'
import { createHandlers } from '@/mocks/handlers'
import { http, HttpResponse } from 'msw'

describe('S3 设置：凭据只写、保存后待重启、刷新保留状态', () => {
  let wrapper: VueWrapper | undefined
  beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
  afterEach(() => { wrapper?.unmount(); server.resetHandlers() })
  afterAll(() => server.close())
  it('配置 S3 可保持新构建写本地，保存清空凭据并展示有效和待重启状态', async () => {
    server.use(...createHandlers({ authEnforced: false }))
    setLocale('zh-CN')
    wrapper = mount(S3SettingsForm, { global: { plugins: [i18n] } })
    await vi.waitFor(() => expect(wrapper!.find('input[name="storage_s3_enabled"]').exists()).toBe(true))
    await wrapper.get('input[name="storage_s3_enabled"]').setValue(true)
    for (const [name, value] of Object.entries({endpoint:'https://s3.example.test',region:'us-east-1',bucket:'artifacts',access_key_id:'private-access-key',secret_access_key:'private-secret-key'})) {
      await wrapper.get(`input[name="storage_${name}"]`).setValue(value)
    }
    await wrapper.get('form').trigger('submit')
    await vi.waitFor(() => expect(wrapper!.find('[data-testid="storage-pending"]').exists()).toBe(true))
    expect(wrapper.get('[data-testid="storage-effective"]').text()).toContain('本地')
    expect((wrapper.get('input[name="storage_secret_access_key"]').element as HTMLInputElement).value).toBe('')
    expect(wrapper.text()).not.toContain('private-secret-key')
    wrapper.unmount()
    wrapper = mount(S3SettingsForm, { global: { plugins: [i18n] } })
    await vi.waitFor(() => expect(wrapper!.find('[data-testid="storage-pending"]').exists()).toBe(true))
    expect((wrapper.get('input[name="storage_access_key_id"]').element as HTMLInputElement).value).toBe('')
    expect((wrapper.get('input[name="storage_bucket"]').element as HTMLInputElement).value).toBe('artifacts')
  })
  it('失败保留草稿，连接测试成功不表示已保存', async () => {
    server.use(...createHandlers({ authEnforced: false }))
    setLocale('zh-CN')
    wrapper = mount(S3SettingsForm, { global: { plugins: [i18n] } })
    await vi.waitFor(() => expect(wrapper!.find('input[name="storage_s3_enabled"]').exists()).toBe(true))
    await wrapper.get('input[name="storage_s3_enabled"]').setValue(true)
    for (const [name, value] of Object.entries({ endpoint:'https://s3.example.test',region:'us-east-1',bucket:'draft-bucket',access_key_id:'key',secret_access_key:'secret' })) {
      await wrapper.get(`input[name="storage_${name}"]`).setValue(value)
    }
    const test = wrapper.findAll('button').find(button => button.text().includes('测试连接'))!
    await test.trigger('click')
    await vi.waitFor(() => expect(wrapper!.text()).toContain('S3 连接验证成功'))
    expect(wrapper.find('[data-testid="storage-pending"]').exists()).toBe(false)
    server.use(http.put('/api/v1/config/s3', () => HttpResponse.json({ code: 'VALIDATION_FAILED', message: '连接失败' }, { status: 422 })))
    await wrapper.get('form').trigger('submit')
    await vi.waitFor(() => expect(wrapper!.text()).toContain('连接失败'))
    expect((wrapper.get('input[name="storage_bucket"]').element as HTMLInputElement).value).toBe('draft-bucket')
    expect(wrapper.find('[data-testid="storage-pending"]').exists()).toBe(false)
  })
})
