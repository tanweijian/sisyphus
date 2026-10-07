import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { mount, type VueWrapper } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { createMemoryHistory, createRouter, type Router } from 'vue-router'
import SetupView from '@/views/SetupView.vue'
import { i18n, setLocale } from '@/i18n'

const field = <T>(value: T) => ({ value, source: 'default', editable: true })
const config = {
  state: 'unselected',
  database: { backend: field('unselected'), postgres: {
    host: field(''), port: field(5432), database: field(''), username: field(''),
    password: { configured: false, source: 'default', editable: true }, tls: field('verify-full'), ca_path: field(''),
  } },
  config_dir: field('/config'), data_dir: field('/data'), local_artifacts: field('/data/artifacts'), master_key_path: field('/data/master.key'),
  retention_days: { ...field(30), restart_required: false }, log_retention_days: { ...field(30), restart_required: false },
  build_data_backend: field('local'),
  s3: { configured: false, endpoint: field(''), region: field(''), bucket: field(''), prefix: field(''), ca_path: field(''), path_style: field(true),
    access_key_id: { configured: false, source: 'default', editable: true }, secret_access_key: { configured: false, source: 'default', editable: true } },
  restart_required: false,
}
const ready = { ...config, state: 'database_ready', database: { ...config.database, backend: { ...field('sqlite'), editable: false } } }
const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })
function button(wrapper: VueWrapper, text: string) {
  const item = wrapper.findAll('button').find(button => button.text().includes(text))
  if (!item) throw new Error(`Missing button: ${text}`)
  return item
}

describe('database-first Setup', () => {
  let wrapper: VueWrapper
  let router: Router
  const fetch = vi.fn()
  beforeEach(async () => {
    setLocale('zh-CN')
    router = createRouter({ history: createMemoryHistory(), routes: [
      { path: '/setup', name: 'setup', component: { template: '<div />' } },
      { path: '/login', name: 'login', component: { template: '<div />' } },
    ] })
    await router.push('/setup')
    vi.stubGlobal('fetch', fetch)
    wrapper = mount(SetupView, { global: { plugins: [createPinia(), router, i18n] } })
  })
  afterEach(() => { wrapper.unmount(); vi.unstubAllGlobals(); fetch.mockReset() })
  async function verify(state = config) {
    fetch.mockResolvedValueOnce(new Response(null, { status: 204 })).mockResolvedValueOnce(json(200, state))
    await wrapper.get('input[name="setup-token"]').setValue('startup-token')
    await button(wrapper, '验证').trigger('click')
    await vi.waitFor(() => expect(wrapper.find('input[name="setup-token"]').exists()).toBe(false))
  }
  async function prepare() {
    fetch.mockResolvedValueOnce(json(200, ready))
    await button(wrapper, '初始化数据库').trigger('click')
    await vi.waitFor(() => expect(wrapper.find('input[name="setup-retention-days"]').exists()).toBe(true))
  }
  it('starts with database selection, not path confirmation, and enables later steps only after preparation', async () => {
    await verify()
    expect(wrapper.find('.setup-paths').exists()).toBe(false)
    expect(wrapper.find('#setup-database-backend').exists()).toBe(true)
    expect(wrapper.find('input[name="admin-password"]').exists()).toBe(false)
    expect(wrapper.find('input[name="setup-retention-days"]').exists()).toBe(false)
    await prepare()
    expect(fetch.mock.calls[2]?.[0]).toBe('/api/v1/auth/setup/database')
    expect(JSON.parse(fetch.mock.calls[2]?.[1].body)).toEqual({ database_backend: 'sqlite' })
    await button(wrapper, '跳过此步').trigger('click')
    fetch.mockResolvedValueOnce(json(201, { username: 'admin', is_admin: true, restart_required: false }))
    await wrapper.get('input[name="admin-password"]').setValue('owner-password')
    await button(wrapper, '创建管理员').trigger('click')
    await vi.waitFor(() => expect(router.currentRoute.value.name).toBe('login'))
    expect(JSON.parse(fetch.mock.calls[3]?.[1].body)).toEqual({ username: 'admin', password: 'owner-password' })
  })
  it('keeps the database step on failure and allows retry', async () => {
    await verify()
    fetch.mockResolvedValueOnce(json(422, { code: 'VALIDATION_FAILED', message: '数据库准备失败' }))
    await button(wrapper, '初始化数据库').trigger('click')
    await vi.waitFor(() => expect(wrapper.get('[role="alert"]').text()).toContain('数据库准备失败'))
    expect(wrapper.find('input[name="setup-retention-days"]').exists()).toBe(false)
    await prepare()
  })
  it('resumes optional settings for a prepared database after a new token', async () => {
    await verify(ready)
    expect(wrapper.find('#setup-database-backend').exists()).toBe(false)
    expect(wrapper.find('input[name="setup-retention-days"]').exists()).toBe(true)
    expect(fetch).toHaveBeenCalledTimes(2)
  })
  it('rejects invalid optional retention without submitting administrator creation', async () => {
    await verify(ready)
    await wrapper.get('input[name="setup-retention-days"]').setValue('0')
    await button(wrapper, '下一步').trigger('click')
    expect(wrapper.get('[role="alert"]').text()).toContain('保留期必须')
    expect(wrapper.find('input[name="admin-password"]').exists()).toBe(false)
    expect(fetch).toHaveBeenCalledTimes(2)
  })
  it('goes to login if another request completed setup during database preparation', async () => {
    await verify()
    fetch.mockResolvedValueOnce(json(404, { code: 'NOT_FOUND', message: 'Setup completed' }))
    await button(wrapper, '初始化数据库').trigger('click')
    await vi.waitFor(() => expect(router.currentRoute.value.name).toBe('login'))
  })
  it('returns to token entry when preparation authorization expires', async () => {
    await verify()
    fetch.mockResolvedValueOnce(json(401, { code: 'UNAUTHORIZED', message: 'expired' }))
    await button(wrapper, '初始化数据库').trigger('click')
    await vi.waitFor(() => expect(wrapper.find('input[name="setup-token"]').exists()).toBe(true))
    expect(wrapper.get('[role="alert"]').text()).toContain('授权已过期')
  })
  it('saves an S3 connection while keeping the default local destination', async () => {
    await verify(ready)
    await wrapper.get('input[name="setup-s3-enabled"]').setValue(true)
    for (const [key, value] of Object.entries({ endpoint: 'https://s3.example.test', region: 'us-east-1', bucket: 'artifacts', 'access-key-id': 'key', 'secret-access-key': 'secret' })) {
      await wrapper.get(`input[name="setup-s3-${key}"]`).setValue(value)
    }
    await button(wrapper, '下一步').trigger('click')
    fetch.mockResolvedValueOnce(json(201, { state: 'completed', username: 'admin', is_admin: true, restart_required: false }))
    await wrapper.get('input[name="admin-password"]').setValue('owner-password')
    await button(wrapper, '创建管理员').trigger('click')
    await vi.waitFor(() => expect(router.currentRoute.value.name).toBe('login'))
    const payload = JSON.parse(fetch.mock.calls[2]?.[1].body)
    expect(payload.s3).toEqual({ endpoint: 'https://s3.example.test', region: 'us-east-1', bucket: 'artifacts', access_key_id: 'key', secret_access_key: 'secret' })
    expect(payload.build_data_backend).toBe('local')
  })
  it('retains the editable S3 draft after a validation failure', async () => {
    const configured = structuredClone(ready)
    await verify(configured)
    await wrapper.get('input[name="setup-s3-enabled"]').setValue(true)
    for (const [key, value] of Object.entries({ endpoint: 'https://s3.example.test', bucket: 'artifacts', 'access-key-id': 'key', 'secret-access-key': 'secret' })) {
      await wrapper.get(`input[name="setup-s3-${key}"]`).setValue(value)
    }
    expect((wrapper.get('input[name="setup-s3-secret-access-key"]').element as HTMLInputElement).disabled).toBe(false)
    expect((wrapper.get('select[name="setup-build-data-backend"]').element as HTMLSelectElement).disabled).toBe(false)
    expect((wrapper.get('input[name="setup-s3-secret-access-key"]').element as HTMLInputElement).value).toBe('secret')
    await wrapper.get('input[name="setup-s3-region"]').setValue('eu-west-1')
    await button(wrapper, '下一步').trigger('click')
    fetch.mockResolvedValueOnce(json(422, { code: 'VALIDATION_FAILED', message: '连接失败' }))
    await wrapper.get('input[name="admin-password"]').setValue('owner-password')
    await button(wrapper, '创建管理员').trigger('click')
    await vi.waitFor(() => expect(wrapper.get('[role="alert"]').text()).toContain('连接失败'))
    const payload = JSON.parse(fetch.mock.calls[2]?.[1].body)
    expect(payload.s3).toMatchObject({ region: 'eu-west-1', access_key_id: 'key', secret_access_key: 'secret' })
    expect(payload.build_data_backend).toBe('local')
    await button(wrapper, '上一步').trigger('click')
    expect((wrapper.get('input[name="setup-s3-region"]').element as HTMLInputElement).value).toBe('eu-west-1')
  })
  it('completes PostgreSQL setup with advanced settings and goes directly to login', async () => {
    const configured = structuredClone(ready)
    configured.database.backend.value = 'postgresql'
    await verify(configured)
    await wrapper.get('input[name="setup-retention-days"]').setValue('14')
    await button(wrapper, '下一步').trigger('click')
    fetch.mockResolvedValueOnce(json(201, { state: 'completed', username: 'admin', is_admin: true, restart_required: false }))
    await wrapper.get('input[name="admin-password"]').setValue('owner-password')
    await button(wrapper, '创建管理员').trigger('click')
    await vi.waitFor(() => expect(router.currentRoute.value.name).toBe('login'))
    const payload = JSON.parse(fetch.mock.calls.at(-1)?.[1]?.body as string)
    expect(payload.retention_days).toBe(14)
    expect(payload).not.toHaveProperty('postgres')
    expect(payload).not.toHaveProperty('database_backend')
  })
  it('prepares PostgreSQL without copying startup-controlled credentials into the request', async () => {
    const configured = structuredClone(config)
    configured.database.backend = { value: 'postgresql', source: 'cli', editable: false }
    configured.database.postgres.host = { value: 'db.example.test', source: 'cli', editable: false }
    configured.database.postgres.password = { configured: true, source: 'cli', editable: false }
    await verify(configured)
    expect((wrapper.get('input[name="setup-postgres-password"]').element as HTMLInputElement).disabled).toBe(true)
    expect((wrapper.get('input[name="setup-postgres-password"]').element as HTMLInputElement).value).toBe('')
    await wrapper.get('input[name="setup-postgres-database"]').setValue('sisyphus')
    await wrapper.get('input[name="setup-postgres-username"]').setValue('app')
    fetch.mockResolvedValueOnce(json(422, { code: 'VALIDATION_FAILED', message: 'PostgreSQL 连接失败' }))
    await button(wrapper, '初始化数据库').trigger('click')
    await vi.waitFor(() => expect(wrapper.get('[role="alert"]').text()).toContain('PostgreSQL 连接失败'))
    const payload = JSON.parse(fetch.mock.calls[2]?.[1].body)
    expect(payload.database_backend).toBe('postgresql')
    expect(payload.postgres).not.toHaveProperty('host')
    expect(payload.postgres).not.toHaveProperty('password')
    expect(payload.postgres.database).toBe('sisyphus')
    expect(payload.postgres.username).toBe('app')
    expect(wrapper.find('input[name="setup-retention-days"]').exists()).toBe(false)
    const prepared = structuredClone(ready)
    prepared.database.backend.value = 'postgresql'
    fetch.mockResolvedValueOnce(json(200, prepared))
    await button(wrapper, '初始化数据库').trigger('click')
    await vi.waitFor(() => expect(wrapper.find('input[name="setup-retention-days"]').exists()).toBe(true))
  })
  it('retains editable optional settings and hides credential values on resumed setup', async () => {
    await verify(ready)
    await wrapper.get('input[name="setup-retention-days"]').setValue('14')
    await button(wrapper, '下一步').trigger('click')
    fetch.mockResolvedValueOnce(json(422, { code: 'VALIDATION_FAILED', message: '创建失败' }))
    await wrapper.get('input[name="admin-password"]').setValue('owner-password')
    await button(wrapper, '创建管理员').trigger('click')
    await vi.waitFor(() => expect(wrapper.get('[role="alert"]').text()).toContain('创建失败'))
    expect(JSON.parse(fetch.mock.calls[2]?.[1].body)).toEqual({ username: 'admin', password: 'owner-password', retention_days: 14 })
  })
})
