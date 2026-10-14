import { http, HttpResponse } from 'msw'
import { runtimeFields, validRuntimePolicy } from '@/api/runtimePolicy'
import { artifactTransferFields, artifactTransferValidationIssues } from '@/utils/artifactTransferSettings'
import { jsonError, validationError } from '../policy'
import type { adminFixtures } from '../fixtures/admin.capabilities'
import type { AdminAdapterContext } from './admin'

type SettingsAdapterContext = Omit<AdminAdapterContext, 'fixtures'> & {
  fixtures: Pick<typeof adminFixtures,
    | 'getSmtpSettings' | 'saveSmtpSettings'
    | 'getArtifactTransferSettings' | 'saveArtifactTransferSettings'
    | 'getInstanceSettings' | 'saveInstanceSettings'
  >
}

/** Global instance settings, including SMTP and transfer limits. */
export function createSettingsHandlers(ctx: SettingsAdapterContext) {
  const { fixtures, guard, globalAdminGuard, sessionUser } = ctx
  return {
    smtpSettingsGet: http.get('/api/v1/config/smtp', ({ request }) => {
      const denied = guard(request) ?? globalAdminGuard(request)
      return denied ?? HttpResponse.json(fixtures.getSmtpSettings())
    }),
    smtpSettingsPut: http.put('/api/v1/config/smtp', async ({ request }) => {
      const denied = guard(request) ?? globalAdminGuard(request)
      if (denied) return denied
      let body: unknown
      try { body = await request.json() } catch { return jsonError(422, 'VALIDATION_FAILED', 'SMTP 配置必须是 JSON 对象') }
      if (typeof body !== 'object' || body === null || Array.isArray(body)) return jsonError(422, 'VALIDATION_FAILED', 'SMTP 配置必须是 JSON 对象')
      const v = body as Record<string, unknown>
      if (Object.keys(v).some(key => !['host', 'port', 'username', 'password', 'tls', 'from_address'].includes(key))) return jsonError(422, 'VALIDATION_FAILED', '禁止未知字段')
      const errors: { path: string; message: string }[] = []
      if (typeof v.host !== 'string' || !v.host.trim()) errors.push({ path: 'host', message: 'SMTP 主机不能为空' })
      if (typeof v.port !== 'number' || !Number.isInteger(v.port) || v.port < 1 || v.port > 65535) errors.push({ path: 'port', message: '端口须在 1..=65535' })
      if (typeof v.from_address !== 'string' || !v.from_address.trim()) errors.push({ path: 'from_address', message: '发件人地址不能为空' })
      if (!['none', 'starttls', 'implicit'].includes(String(v.tls))) errors.push({ path: 'tls', message: '连接加密模式无效' })
      for (const field of ['username', 'password']) if (v[field] != null && typeof v[field] !== 'string') errors.push({ path: field, message: '必须是字符串或 null' })
      if (errors.length) return validationError(errors, 'SMTP 配置校验失败')
      return HttpResponse.json(fixtures.saveSmtpSettings(body as import('@/api/types').SmtpConfigRequest, sessionUser(request) ?? 'admin'))
    }),
    artifactTransferSettingsGet: http.get('/api/v1/config/artifact-transfer', ({ request }) => {
      const denied = guard(request) ?? globalAdminGuard(request)
      return denied ?? HttpResponse.json(fixtures.getArtifactTransferSettings())
    }),
    artifactTransferSettingsPut: http.put('/api/v1/config/artifact-transfer', async ({ request }) => {
      const denied = guard(request) ?? globalAdminGuard(request)
      if (denied) return denied
      let body: unknown
      try { body = await request.json() } catch { return jsonError(422, 'VALIDATION_FAILED', '设置必须是 JSON 对象') }
      if (typeof body !== 'object' || body === null || Array.isArray(body)) return jsonError(422, 'VALIDATION_FAILED', '设置必须是 JSON 对象')
      const values = body as Record<string, unknown>
      if (Object.keys(values).length !== artifactTransferFields.length || artifactTransferFields.some(({ field }) => !(field in values))) return jsonError(422, 'VALIDATION_FAILED', '必须提供六个整数字节字段，禁止未知字段')
      const errors = artifactTransferValidationIssues(values).map(({ path, message }) => ({ path, message: message === 'invalidCombination' ? '单文件限额不得大于单任务发布限额' : '须为允许范围内的整数字节数' }))
      if (errors.length) return validationError(errors, '产物传输设置校验失败')
      return HttpResponse.json(fixtures.saveArtifactTransferSettings(body as import('@/api/types').ArtifactTransferLimits, sessionUser(request) ?? 'admin'))
    }),
    instanceSettingsGet: http.get('/api/v1/config/instance', ({ request }) => {
      const denied = guard(request) ?? globalAdminGuard(request)
      return denied ?? HttpResponse.json(fixtures.getInstanceSettings())
    }),
    instanceSettingsPut: http.put('/api/v1/config/instance', async ({ request }) => {
      const denied = guard(request) ?? globalAdminGuard(request)
      if (denied) return denied
      let body: unknown
      try { body = await request.json() } catch { return jsonError(422, 'VALIDATION_FAILED', '设置必须是 JSON 对象') }
      if (typeof body !== 'object' || body === null || Array.isArray(body)) return jsonError(422, 'VALIDATION_FAILED', '设置必须是 JSON 对象')
      const values = body as Record<string, unknown>
      const security = values.registration_enabled != null || values.metrics_auth != null
      const runtime = values.runtime != null
      if (Object.keys(values).some(key => !['registration_enabled', 'metrics_auth', 'runtime'].includes(key)) || (!security && !runtime) ||
          (security && (typeof values.registration_enabled !== 'boolean' || typeof values.metrics_auth !== 'boolean'))) return jsonError(422, 'VALIDATION_FAILED', '必须提供完整的设置组，禁止未知字段')
      if (runtime && (typeof values.runtime !== 'object' || Array.isArray(values.runtime) ||
          Object.keys(values.runtime as object).length !== 4 || Object.keys(values.runtime as object).some(key => !(runtimeFields as readonly string[]).includes(key)) ||
          !validRuntimePolicy(values.runtime as import('@/api/types').RuntimePolicy))) return jsonError(422, 'VALIDATION_FAILED', '运行策略超出有效范围')
      const update = { ...(security ? { registration_enabled: values.registration_enabled, metrics_auth: values.metrics_auth } : {}), ...(runtime ? { runtime: values.runtime } : {}) }
      return HttpResponse.json(fixtures.saveInstanceSettings(update as import('@/api/types').InstanceSettingsUpdate, sessionUser(request) ?? 'admin'))
    }),
  }
}
