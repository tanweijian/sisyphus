import type { InstanceSettings, InstanceSettingsUpdate, RuntimePolicy, InstanceSettingsResponse, ArtifactTransferLimits, ArtifactTransferSettingsResponse, AuditEventDto } from '@/api/types'

import { runtimeDefaults, runtimeFields } from '@/api/runtimePolicy'
import { artifactTransferFields, defaultArtifactTransferLimits } from '@/utils/artifactTransferSettings'
import { NOW } from './shared'
import { collectionReset } from './reset'

// ---------------------------------------------------------------------------
// 审计日志（spec #110，ADR-0015）：全局 admin 安全事件回放 fixture。
// 覆盖多用户/多项目/多事件类型（含机密只记名 detail、非项目域 project=null），
// 时间倒序（新事件在前——查询契约由后端保证，fixture 生成即倒序）。
// handlers 层的机密写/删同步 insertAudit（页面动作 → 审计可回放闭环）。
// ---------------------------------------------------------------------------

interface FixtureAuditEntry {
  id: number
  ts: number
  actor: string
  event: AuditEventDto
  project: string | null
  detail: Record<string, unknown> | null
}

/** 全量审计条目（生成即按 ts 倒序；id 递增——新事件 id 更大）。 */
const AUDIT: FixtureAuditEntry[] = (() => {
  interface Seed {
    actor: string
    event: AuditEventDto
    project: string | null
    detail: Record<string, unknown> | null
    agoMs: number
  }
  const seeds: Seed[] = [
    { actor: 'admin', event: 'secret_created', project: 'web-app', detail: { secret: 'NPM_TOKEN' }, agoMs: 2 * 3600e3 },
    { actor: 'alice', event: 'login_success', project: null, detail: null, agoMs: 5 * 3600e3 },
    { actor: 'admin', event: 'scm_credential_set', project: 'api-gateway', detail: null, agoMs: 9 * 3600e3 },
    { actor: 'admin', event: 'secret_overwritten', project: 'web-app', detail: { secret: 'DEPLOY_KEY' }, agoMs: 26 * 3600e3 },
    { actor: 'bob', event: 'login_failure', project: null, detail: null, agoMs: 30 * 3600e3 },
    { actor: 'admin', event: 'user_created', project: null, detail: { username: 'bob' }, agoMs: 2 * 86400e3 },
    { actor: 'alice', event: 'member_roles_changed', project: 'web-app', detail: { members: [{ username: 'bob', role: 'viewer' }] }, agoMs: 3 * 86400e3 },
    { actor: 'admin', event: 'pat_created', project: null, detail: { name: 'ci-token' }, agoMs: 4 * 86400e3 },
    { actor: 'admin', event: 'secret_created', project: 'api-gateway', detail: { secret: 'DOCKERHUB_TOKEN' }, agoMs: 5 * 86400e3 },
    { actor: 'alice', event: 'project_created', project: 'web-app', detail: null, agoMs: 6 * 86400e3 },
    { actor: 'admin', event: 'agent_registered', project: null, detail: { agent: 'build-01' }, agoMs: 7 * 86400e3 },
    { actor: 'admin', event: 'agent_created', project: null, detail: { agent: 'build-02' }, agoMs: 8 * 86400e3 },
    { actor: 'alice', event: 'login_success', project: null, detail: null, agoMs: 9 * 86400e3 },
    { actor: 'bob', event: 'login_success', project: null, detail: null, agoMs: 10 * 86400e3 },
    { actor: 'admin', event: 'password_reset', project: null, detail: { username: 'bob' }, agoMs: 12 * 86400e3 },
    { actor: 'admin', event: 'pat_revoked', project: null, detail: { name: 'old-token' }, agoMs: 15 * 86400e3 },
    { actor: 'admin', event: 'user_disabled', project: null, detail: { username: 'carol' }, agoMs: 20 * 86400e3 },
    { actor: 'admin', event: 'agent_disabled', project: null, detail: { agent: 'build-07' }, agoMs: 25 * 86400e3 },
    { actor: 'alice', event: 'logout', project: null, detail: null, agoMs: 30 * 86400e3 },
    { actor: 'admin', event: 'secret_deleted', project: 'web-app', detail: { secret: 'OLD_TOKEN' }, agoMs: 40 * 86400e3 },
    { actor: 'admin', event: 'user_enabled', project: null, detail: { username: 'bob' }, agoMs: 50 * 86400e3 },
    { actor: 'admin', event: 'secret_created', project: 'web-app', detail: { secret: 'SSH_HOST_KEY' }, agoMs: 60 * 86400e3 },
  ]
  // ts = NOW - agoMs（晚事件 agoMs 更小 → 排前，时间倒序成立）。
  const rows = seeds.map((s, i) => ({
    id: seeds.length - i,
    ts: NOW - s.agoMs,
    actor: s.actor,
    event: s.event,
    project: s.project,
    detail: s.detail,
  }))
  // 双保险排序：不依赖 seeds 书写顺序（ts 倒序 → id 倒序）。
  return rows.sort((a, b) => b.ts - a.ts)
})()

/** 下一行 id（handlers 层动作落审计时取用；递增不回收）。 */
let auditNextId = AUDIT.length + 1

/** 落一条审计事件（handlers 层动作闭环调用：机密写/删等）。 */
export function insertAudit(
  actor: string,
  event: AuditEventDto,
  project: string | null,
  detail: Record<string, unknown> | null,
): void {
  AUDIT.unshift({ id: auditNextId++, ts: Date.now(), actor, event, project, detail })
}

/** 审计查询（过滤全部可选 AND 组合 + limit/offset 分页；时间倒序由
 *  AUDIT 生成序保证）。参数合法性（limit 1..=200 / offset 非负 / event
 *  取值域）由 handler 层 422 裁决（audit.rs parse_filter/parse_paging 同形），
 *  这里只做纯查询。 */
export function queryAudit(filter: {
  since?: number
  until?: number
  user?: string
  project?: string
  event?: AuditEventDto
  limit: number
  offset: number
}): FixtureAuditEntry[] {
  const limit = filter.limit
  const matched = AUDIT.filter(
    (e) =>
      (filter.since == null || e.ts >= filter.since) &&
      (filter.until == null || e.ts <= filter.until) &&
      (filter.user == null || filter.user === '' || e.actor === filter.user) &&
      (filter.project == null || filter.project === '' || e.project === filter.project) &&
      (filter.event == null || e.event === filter.event),
  )
  return matched.slice(filter.offset, filter.offset + limit)
}

const effectiveArtifactTransfer = { ...defaultArtifactTransferLimits }
let savedArtifactTransfer = { ...effectiveArtifactTransfer }

export function getArtifactTransferSettings(): ArtifactTransferSettingsResponse {
  const pending_restart = artifactTransferFields.map(({ field }) => field).filter(field => savedArtifactTransfer[field] !== effectiveArtifactTransfer[field])
  return { saved: { ...savedArtifactTransfer }, effective: { ...effectiveArtifactTransfer }, pending_restart, restart_required: pending_restart.length > 0 }
}

export function saveArtifactTransferSettings(limits: ArtifactTransferLimits, actor: string): ArtifactTransferSettingsResponse {
  if (artifactTransferFields.some(({ field }) => limits[field] !== savedArtifactTransfer[field])) {
    insertAudit(actor, 'instance_settings_changed', null, { group: 'artifact_transfer', before: { ...savedArtifactTransfer }, after: { ...limits } })
    savedArtifactTransfer = { ...limits }
  }
  return getArtifactTransferSettings()
}

let effectiveInstanceSettings: InstanceSettings = { registration_enabled: false, metrics_auth: true, runtime: { ...runtimeDefaults } }
let savedInstanceSettings: InstanceSettings = structuredClone(effectiveInstanceSettings)

/** Compare each typed field against the immutable process snapshot. */
export function getInstanceSettings(): InstanceSettingsResponse {
  const pending_restart: InstanceSettingsResponse['pending_restart'] = (['registration_enabled', 'metrics_auth'] as const)
    .filter(field => savedInstanceSettings[field] !== effectiveInstanceSettings[field])
  for (const field of runtimeFields) {
    if (savedInstanceSettings.runtime[field] !== effectiveInstanceSettings.runtime[field]) pending_restart.push(`runtime.${field}`)
  }
  return { saved: structuredClone(savedInstanceSettings), effective: structuredClone(effectiveInstanceSettings), pending_restart, restart_required: pending_restart.length > 0 }
}

export function saveInstanceSettings(update: InstanceSettingsUpdate, actor: string): InstanceSettingsResponse {
  const settings = { ...savedInstanceSettings, ...update }
  if (JSON.stringify(settings) !== JSON.stringify(savedInstanceSettings)) {
    insertAudit(actor, 'instance_settings_changed', null, { before: structuredClone(savedInstanceSettings), after: structuredClone(settings) })
    savedInstanceSettings = structuredClone(settings)
  }
  return getInstanceSettings()
}

let smtpSettings: import('@/api/types').SmtpConfigResponse | undefined
export function getSmtpSettings(): import('@/api/types').SmtpConfigState {
  return smtpSettings ? { configured: true, config: { ...smtpSettings } } : { configured: false }
}
export function saveSmtpSettings(input: import('@/api/types').SmtpConfigRequest, actor: string): import('@/api/types').SmtpConfigState {
  const { password, ...values } = input
  const passwordChanged = password != null
  smtpSettings = { ...values, username: values.username ?? null, password_set: passwordChanged ? password !== '' : (smtpSettings?.password_set ?? false) }
  insertAudit(actor, 'smtp_config_changed', null, { ...values, username: values.username ?? null, password_changed: passwordChanged })
  return getSmtpSettings()
}
/** Setup values are effective when business services first activate. */
export function activateInitialRuntimePolicy(runtime: RuntimePolicy) {
  savedInstanceSettings.runtime = { ...runtime }
  effectiveInstanceSettings = structuredClone(savedInstanceSettings)
}

const resetAudit = collectionReset(AUDIT)
const initialInstanceSettings = structuredClone(effectiveInstanceSettings)
export function resetAdminFixtures() {
  resetAudit()
  auditNextId = AUDIT.length + 1
  savedArtifactTransfer = { ...effectiveArtifactTransfer }
  effectiveInstanceSettings = structuredClone(initialInstanceSettings)
  savedInstanceSettings = structuredClone(initialInstanceSettings)
  smtpSettings = undefined
}
