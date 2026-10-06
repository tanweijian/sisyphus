import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { createMemoryHistory, createRouter, type Router } from 'vue-router'
import SetupView from '@/views/SetupView.vue'
import { i18n, setLocale } from '@/i18n'

function jsonResponse(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  })
}

function button(wrapper: VueWrapper, label: string) {
  const found = wrapper.findAll('button').find((item) => item.text().includes(label))
  if (!found) throw new Error(`Missing button: ${label}`)
  return found
}

async function advanceToStorage(wrapper: VueWrapper): Promise<void> {
  await vi.waitFor(() => expect(wrapper.find('.setup-paths').exists()).toBe(true))
  await button(wrapper, '下一步').trigger('click')
  await vi.waitFor(() => expect(wrapper.find('input[name="setup-retention-days"]').exists()).toBe(true))
}

async function advanceToAdmin(wrapper: VueWrapper): Promise<void> {
  await advanceToStorage(wrapper)
  await button(wrapper, '下一步').trigger('click')
  await vi.waitFor(() => expect(wrapper.find('input[name="admin-username"]').exists()).toBe(true))
}

const setupPaths = {
  config_dir: { value: '/config', source: 'environment', editable: false },
  data_dir: { value: '/data', source: 'environment', editable: false },
  local_artifacts: { value: '/data/artifacts', source: 'environment', editable: false },
  master_key_path: { value: '/keys/master.key', source: 'config_file', editable: false },
  retention_days: { value: 30, source: 'default', editable: true, restart_required: true },
  log_retention_days: { value: 30, source: 'default', editable: true, restart_required: true },
  build_data_backend: { value: 'local', source: 'default', editable: true },
  s3: {
    configured: false,
    endpoint: { value: '', source: 'default', editable: true },
    region: { value: '', source: 'default', editable: true },
    bucket: { value: '', source: 'default', editable: true },
    prefix: { value: '', source: 'default', editable: true },
    ca_path: { value: '', source: 'default', editable: true },
    path_style: { value: true, source: 'default', editable: true },
    access_key_id: { configured: false, source: 'default', editable: true },
    secret_access_key: { configured: false, source: 'default', editable: true },
  },
  restart_required: true,
}

describe('first-run Setup', () => {
  let router: Router
  let wrapper: VueWrapper
  const fetchMock = vi.fn()

  beforeEach(async () => {
    setLocale('zh-CN')
    const pinia = createPinia()
    setActivePinia(pinia)
    router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/setup', name: 'setup', component: { template: '<div />' } },
        { path: '/login', name: 'login', component: { template: '<div />' } },
      ],
    })
    await router.push('/setup')
    await router.isReady()
    globalThis.fetch = fetchMock
    wrapper = mount(SetupView, { global: { plugins: [pinia, router, i18n] } })
  })

  afterEach(() => {
    wrapper.unmount()
    vi.restoreAllMocks()
    fetchMock.mockReset()
  })

  it('shows startup paths with consistent separators', async () => {
    const config = structuredClone(setupPaths)
    config.data_dir.value = './data'
    config.local_artifacts.value = './data\\artifacts'
    config.master_key_path.value = './data\\master.key'
    fetchMock
      .mockResolvedValueOnce(new Response(null, { status: 204 }))
      .mockResolvedValueOnce(jsonResponse(200, config))

    await wrapper.get('input[name="setup-token"]').setValue('setup-token')
    await button(wrapper, '验证').trigger('click')
    await vi.waitFor(() => expect(wrapper.find('.setup-paths').exists()).toBe(true))

    expect(wrapper.findAll('.setup-paths code').map((path) => path.text())).toEqual([
      '/config',
      './data',
      './data/artifacts',
      './data/master.key',
    ])
  })

  it('exchanges the token in a POST body, then creates the first admin and goes to login', async () => {
    fetchMock
      .mockResolvedValueOnce(new Response(null, { status: 204 }))
      .mockResolvedValueOnce(jsonResponse(200, setupPaths))
      .mockResolvedValueOnce(jsonResponse(201, { username: 'owner', is_admin: true }))

    expect(wrapper.text()).not.toContain('验证部署者身份')
    expect(wrapper.text()).not.toContain('构建机')
    expect(wrapper.text()).not.toContain('全部跳过')
    await wrapper.get('input[name="setup-token"]').setValue('secret-setup-token')
    await button(wrapper, '验证').trigger('click')
    await vi.waitFor(() => expect(wrapper.find('.setup-paths').exists()).toBe(true))
    expect(wrapper.find('input[name="admin-username"]').exists()).toBe(false)
    expect(wrapper.text()).toContain('/config')
    expect(wrapper.text()).toContain('/data/artifacts')
    expect(wrapper.text()).toContain('/keys/master.key')
    expect(wrapper.text()).toContain('环境变量')
    expect(wrapper.text()).toContain('只读')
    expect(wrapper.text()).toContain('重启 Server')
    await button(wrapper, '下一步').trigger('click')
    expect((wrapper.get('input[name="setup-retention-days"]').element as HTMLInputElement).value).toBe('30')
    expect((wrapper.get('input[name="setup-log-retention-days"]').element as HTMLInputElement).value).toBe('30')
    expect(wrapper.text()).not.toContain('注册 Agent')
    expect(wrapper.text()).not.toContain('创建项目')
    const [verifyUrl, verifyInit] = fetchMock.mock.calls[0] as [string, RequestInit]
    expect(verifyUrl).toBe('/api/v1/auth/setup/verify')
    expect(JSON.parse(verifyInit.body as string)).toEqual({ token: 'secret-setup-token' })
    expect(verifyInit.credentials).toBe('include')
    expect(fetchMock.mock.calls[1]?.[0]).toBe('/api/v1/auth/setup/config')

    await wrapper.get('input[name="setup-retention-days"]').setValue('14')
    await wrapper.get('input[name="setup-log-retention-days"]').setValue('21')
    await button(wrapper, '下一步').trigger('click')
    await wrapper.get('input[name="admin-username"]').setValue('owner')
    await wrapper.get('input[name="admin-password"]').setValue('owner-password')
    await button(wrapper, '创建管理员').trigger('click')
    await vi.waitFor(() => expect(router.currentRoute.value.name).toBe('login'))
    const [completeUrl, completeInit] = fetchMock.mock.calls[2] as [string, RequestInit]
    expect(completeUrl).toBe('/api/v1/auth/setup/complete')
    expect(JSON.parse(completeInit.body as string)).toEqual({
      username: 'owner',
      password: 'owner-password',
      retention_days: 14,
      log_retention_days: 21,
    })
    expect(fetchMock.mock.calls.some(([url]) => url === '/api/v1/auth/login')).toBe(false)
  })

  it('shows an invalid token error and preserves the ability to correct it', async () => {
    fetchMock
      .mockResolvedValueOnce(jsonResponse(401, { code: 'SETUP_TOKEN_INVALID', message: 'Token 无效' }))
      .mockResolvedValueOnce(new Response(null, { status: 204 }))
      .mockResolvedValueOnce(jsonResponse(200, setupPaths))
    await wrapper.get('input[name="setup-token"]').setValue('wrong')
    await button(wrapper, '验证').trigger('click')
    await vi.waitFor(() => expect(wrapper.get('[role="alert"]').text()).toContain('Token 无效'))
    await wrapper.get('input[name="setup-token"]').setValue('correct')
    await button(wrapper, '验证').trigger('click')
    await vi.waitFor(() => expect(wrapper.find('.setup-paths').exists()).toBe(true))
  })

  it('returns to token entry when the short-lived Setup authorization expires', async () => {
    fetchMock
      .mockResolvedValueOnce(new Response(null, { status: 204 }))
      .mockResolvedValueOnce(jsonResponse(200, setupPaths))
      .mockResolvedValueOnce(jsonResponse(401, { code: 'UNAUTHORIZED', message: 'expired' }))
    await wrapper.get('input[name="setup-token"]').setValue('token')
    await button(wrapper, '验证').trigger('click')
    await advanceToAdmin(wrapper)
    await wrapper.get('input[name="admin-password"]').setValue('long-password')
    await button(wrapper, '创建管理员').trigger('click')
    await vi.waitFor(() => expect(wrapper.find('input[name="setup-token"]').exists()).toBe(true))
    expect(wrapper.get('[role="alert"]').text()).toContain('授权已过期')
  })

  it('keeps an invalid retention draft and does not complete setup', async () => {
    fetchMock
      .mockResolvedValueOnce(new Response(null, { status: 204 }))
      .mockResolvedValueOnce(jsonResponse(200, setupPaths))
    await wrapper.get('input[name="setup-token"]').setValue('token')
    await button(wrapper, '验证').trigger('click')
    await advanceToStorage(wrapper)
    await wrapper.get('input[name="setup-retention-days"]').setValue('0')
    await button(wrapper, '下一步').trigger('click')
    expect((wrapper.get('input[name="setup-retention-days"]').element as HTMLInputElement).value).toBe('0')
    expect(wrapper.get('[role="alert"]').text()).toContain('保留期必须')
    expect(fetchMock).toHaveBeenCalledTimes(2)
  })

  it('skips optional storage changes before creating the admin', async () => {
    fetchMock
      .mockResolvedValueOnce(new Response(null, { status: 204 }))
      .mockResolvedValueOnce(jsonResponse(200, setupPaths))
      .mockResolvedValueOnce(jsonResponse(201, { username: 'admin', is_admin: true, restart_required: false }))
    await wrapper.get('input[name="setup-token"]').setValue('token')
    await button(wrapper, '验证').trigger('click')
    await advanceToStorage(wrapper)
    await wrapper.get('input[name="setup-retention-days"]').setValue('14')
    await button(wrapper, '跳过此步').trigger('click')
    await vi.waitFor(() => expect(wrapper.find('input[name="admin-password"]').exists()).toBe(true))
    await wrapper.get('input[name="admin-password"]').setValue('owner-password')
    await button(wrapper, '创建管理员').trigger('click')
    await vi.waitFor(() => expect(router.currentRoute.value.name).toBe('login'))
    const payload = JSON.parse((fetchMock.mock.calls[2]?.[1] as RequestInit).body as string)
    expect(payload).toEqual({ username: 'admin', password: 'owner-password' })
  })

  it('submits a new S3 backend and holds the restart instruction after completion', async () => {
    fetchMock
      .mockResolvedValueOnce(new Response(null, { status: 204 }))
      .mockResolvedValueOnce(jsonResponse(200, setupPaths))
      .mockResolvedValueOnce(jsonResponse(201, { username: 'admin', is_admin: true, restart_required: true }))
    await wrapper.get('input[name="setup-token"]').setValue('token')
    await button(wrapper, '验证').trigger('click')
    await advanceToStorage(wrapper)
    await wrapper.get('input[name="setup-s3-enabled"]').setValue(true)
    await wrapper.get('input[name="setup-s3-endpoint"]').setValue('https://s3.example.test')
    await wrapper.get('input[name="setup-s3-region"]').setValue('us-east-1')
    await wrapper.get('input[name="setup-s3-bucket"]').setValue('artifacts')
    await wrapper.get('input[name="setup-s3-access-key-id"]').setValue('key')
    await wrapper.get('input[name="setup-s3-secret-access-key"]').setValue('secret')
    await button(wrapper, '下一步').trigger('click')
    await wrapper.get('input[name="admin-password"]').setValue('owner-password')
    await button(wrapper, '创建管理员').trigger('click')
    await vi.waitFor(() => expect(wrapper.text()).toContain('初始化完成，请重启 Server'))
    const payload = JSON.parse((fetchMock.mock.calls[2]?.[1] as RequestInit).body as string)
    expect(payload.s3).toEqual({ endpoint: 'https://s3.example.test', region: 'us-east-1', bucket: 'artifacts', access_key_id: 'key', secret_access_key: 'secret' })
    expect(payload.build_data_backend).toBe('s3')
    expect(router.currentRoute.value.name).toBe('setup')
    await button(wrapper, '登录').trigger('click')
    await vi.waitFor(() => expect(router.currentRoute.value.name).toBe('login'))
  })

  it('redacts environment credentials and submits only editable S3 fields', async () => {
    const configured = structuredClone(setupPaths)
    configured.s3.configured = true
    configured.s3.endpoint = { value: 'https://s3.example.test', source: 'environment', editable: false }
    configured.s3.bucket = { value: 'artifacts', source: 'environment', editable: false }
    configured.s3.secret_access_key = { configured: true, source: 'environment', editable: false }
    configured.s3.region = { value: 'us-east-1', source: 'config_file', editable: true }
    fetchMock
      .mockResolvedValueOnce(new Response(null, { status: 204 }))
      .mockResolvedValueOnce(jsonResponse(200, configured))
      .mockResolvedValueOnce(jsonResponse(422, { code: 'VALIDATION_FAILED', message: '连接失败' }))
    await wrapper.get('input[name="setup-token"]').setValue('token')
    await button(wrapper, '验证').trigger('click')
    await advanceToStorage(wrapper)
    expect((wrapper.get('input[name="setup-s3-endpoint"]').element as HTMLInputElement).disabled).toBe(true)
    expect((wrapper.get('input[name="setup-s3-secret-access-key"]').element as HTMLInputElement).disabled).toBe(true)
    expect(wrapper.text()).toContain('已配置')
    expect(wrapper.html()).not.toContain('env-secret')
    await wrapper.get('input[name="setup-s3-region"]').setValue('eu-west-1')
    await button(wrapper, '下一步').trigger('click')
    await wrapper.get('input[name="admin-password"]').setValue('owner-password')
    await button(wrapper, '创建管理员').trigger('click')
    await vi.waitFor(() => expect(wrapper.get('[role="alert"]').text()).toContain('连接失败'))
    const payload = JSON.parse((fetchMock.mock.calls[2]?.[1] as RequestInit).body as string)
    expect(payload.s3).toEqual({ region: 'eu-west-1' })
    await button(wrapper, '上一步').trigger('click')
    expect((wrapper.get('input[name="setup-s3-region"]').element as HTMLInputElement).value).toBe('eu-west-1')
  })

  it('shows the active archive backend while submitting an explicit local choice with S3', async () => {
    const configured = structuredClone(setupPaths)
    configured.s3.configured = true
    configured.build_data_backend = { value: 's3', source: 'default', editable: true }
    fetchMock
      .mockResolvedValueOnce(new Response(null, { status: 204 }))
      .mockResolvedValueOnce(jsonResponse(200, configured))
      .mockResolvedValueOnce(jsonResponse(201, { username: 'admin', is_admin: true, restart_required: true }))

    await wrapper.get('input[name="setup-token"]').setValue('token')
    await button(wrapper, '验证').trigger('click')
    await advanceToStorage(wrapper)
    expect(wrapper.text()).toContain('S3 当前生效')
    await wrapper.get('select[name="setup-build-data-backend"]').setValue('local')
    await button(wrapper, '下一步').trigger('click')
    await wrapper.get('input[name="admin-password"]').setValue('owner-password')
    await button(wrapper, '创建管理员').trigger('click')
    await vi.waitFor(() => expect(wrapper.text()).toContain('初始化完成，请重启 Server'))
    const payload = JSON.parse((fetchMock.mock.calls[2]?.[1] as RequestInit).body as string)
    expect(payload.build_data_backend).toBe('local')
  })

  it('keeps an environment-controlled archive backend read only in the Web request', async () => {
    const configured = structuredClone(setupPaths)
    configured.s3.configured = true
    configured.build_data_backend = { value: 'local', source: 'environment', editable: false }
    fetchMock
      .mockResolvedValueOnce(new Response(null, { status: 204 }))
      .mockResolvedValueOnce(jsonResponse(200, configured))
      .mockResolvedValueOnce(jsonResponse(201, { username: 'admin', is_admin: true, restart_required: true }))

    await wrapper.get('input[name="setup-token"]').setValue('token')
    await button(wrapper, '验证').trigger('click')
    await advanceToStorage(wrapper)
    expect((wrapper.get('select[name="setup-build-data-backend"]').element as HTMLSelectElement).disabled).toBe(true)
    expect(wrapper.text()).toContain('local 当前生效')
    await wrapper.get('input[name="setup-log-retention-days"]').setValue('21')
    await button(wrapper, '下一步').trigger('click')
    await wrapper.get('input[name="admin-password"]').setValue('owner-password')
    await button(wrapper, '创建管理员').trigger('click')
    await vi.waitFor(() => expect(wrapper.text()).toContain('初始化完成，请重启 Server'))
    const payload = JSON.parse((fetchMock.mock.calls[2]?.[1] as RequestInit).body as string)
    expect(payload).not.toHaveProperty('build_data_backend')
    expect(payload.log_retention_days).toBe(21)
  })

  it('keeps PostgreSQL CLI credentials masked and submits only editable fields', async () => {
    const configured = structuredClone(setupPaths) as typeof setupPaths & { database: unknown }
    const editable = (value: unknown) => ({ value, source: 'default', editable: true, restart_required: true })
    configured.database = {
      backend: { value: 'postgresql', source: 'cli', editable: false, restart_required: true },
      postgres: {
        host: { value: 'db.example.test', source: 'cli', editable: false, restart_required: true },
        port: editable(5432), database: editable(''), username: editable(''),
        password: { configured: true, source: 'cli', editable: false, restart_required: true },
        tls: editable('verify-full'), ca_path: editable(''),
      },
    }
    fetchMock
      .mockResolvedValueOnce(new Response(null, { status: 204 }))
      .mockResolvedValueOnce(jsonResponse(200, configured))
      .mockResolvedValueOnce(jsonResponse(422, { code: 'VALIDATION_FAILED', message: 'PostgreSQL 连接失败' }))
    await wrapper.get('input[name="setup-token"]').setValue('token')
    await button(wrapper, '验证').trigger('click')
    await advanceToStorage(wrapper)
    expect((wrapper.get('#setup-database-backend').element as HTMLSelectElement).disabled).toBe(true)
    expect((wrapper.get('input[name="setup-postgres-host"]').element as HTMLInputElement).disabled).toBe(true)
    expect((wrapper.get('input[name="setup-postgres-password"]').element as HTMLInputElement).disabled).toBe(true)
    expect(wrapper.html()).not.toContain('cli-secret')
    await wrapper.get('input[name="setup-postgres-database"]').setValue('sisyphus')
    await wrapper.get('input[name="setup-postgres-username"]').setValue('app')
    await button(wrapper, '下一步').trigger('click')
    await wrapper.get('input[name="admin-password"]').setValue('owner-password')
    await button(wrapper, '创建管理员').trigger('click')
    await vi.waitFor(() => expect(wrapper.get('[role="alert"]').text()).toContain('PostgreSQL 连接失败'))
    const payload = JSON.parse((fetchMock.mock.calls[2]?.[1] as RequestInit).body as string)
    expect(payload.database_backend).toBe('postgresql')
    expect(payload.postgres).toEqual({ database: 'sisyphus', username: 'app' })
  })

  it('does not skip required PostgreSQL settings with optional storage', async () => {
    const configured = structuredClone(setupPaths) as typeof setupPaths & { database: unknown }
    const editable = (value: unknown) => ({ value, source: 'default', editable: true, restart_required: true })
    configured.database = {
      backend: editable('unselected'),
      postgres: {
        host: editable(''), port: editable(5432), database: editable(''), username: editable(''),
        password: { configured: false, source: 'default', editable: true, restart_required: true },
        tls: editable('verify-full'), ca_path: editable(''),
      },
    }
    fetchMock
      .mockResolvedValueOnce(new Response(null, { status: 204 }))
      .mockResolvedValueOnce(jsonResponse(200, configured))
    await wrapper.get('input[name="setup-token"]').setValue('token')
    await button(wrapper, '验证').trigger('click')
    await advanceToStorage(wrapper)
    await wrapper.get('#setup-database-backend').setValue('postgresql')
    await button(wrapper, '跳过此步').trigger('click')
    expect(wrapper.get('[role="alert"]').text()).toContain('PostgreSQL')
    expect(wrapper.find('input[name="admin-username"]').exists()).toBe(false)
  })
})
