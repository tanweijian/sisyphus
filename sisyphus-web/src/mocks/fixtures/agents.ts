import type { AgentResponse, PatchAgentRequest, CacheEntry, UpgradePackageResponse, VersionDto, WorkspaceEntry } from '@/api/types'

import { NOW, mulberry32 } from './shared'
import { collectionReset } from './reset'

// ---------------------------------------------------------------------------
// Agent fixture（多状态：在线/离线/停用/排空升级中/版本不兼容）
//
// cpu_usage / memory_usage（契约票 #102）：随心跳上报的利用率百分比。
// 上报能力自 Agent v1.4 起——更旧版本（build-05 v1.3.0、build-07 v0.9.5）
// 固定 null（页面「—」路径）；离线 Agent 保留最后心跳值（与 disk_usage
// 现状一致）。新建 Agent 条目（未上线无心跳）同样为 null。
// ---------------------------------------------------------------------------

const AGENT_VERSION_TARGET: VersionDto = { major: 1, minor: 5, patch: 0 }

function version(major: number, minor: number, patch: number): VersionDto {
  return { major, minor, patch }
}

function disk(usedGb: number, cacheMb: number, workspaceMb: number) {
  return {
    volumes: [{ mount_point: '/', total_bytes: 500e9, free_bytes: (500 - usedGb) * 1e9 }],
    cache_bytes: cacheMb * 1e6,
    workspace_bytes: workspaceMb * 1e6,
  }
}

const AGENTS: AgentResponse[] = [
  {
    name: 'build-01',
    online: true,
    disabled: false,
    system_labels: ['linux', 'docker'],
    custom_labels: ['rust'],
    max_concurrency: 4,
    active_jobs: 1,
    last_seen_at: NOW - 15e3,
    disk_usage: disk(120, 2400, 1800),
    agent_version: AGENT_VERSION_TARGET,
    version_compatible: true,
    draining: false,
    upgrade_phase: null,
    upgrade_error: null,
    cpu_usage: 48,
    memory_usage: 41,
    created_at: NOW - 60 * 86400e3,
    updated_at: NOW - 15e3,
  },
  {
    name: 'build-02',
    online: true,
    disabled: false,
    system_labels: ['linux'],
    custom_labels: [],
    max_concurrency: 2,
    active_jobs: 0,
    last_seen_at: NOW - 22e3,
    disk_usage: disk(80, 900, 300),
    agent_version: version(1, 4, 2),
    version_compatible: true,
    draining: false,
    upgrade_phase: null,
    upgrade_error: null,
    cpu_usage: 3,
    memory_usage: 12,
    created_at: NOW - 55 * 86400e3,
    updated_at: NOW - 22e3,
  },
  {
    name: 'build-03',
    online: true,
    disabled: false,
    system_labels: ['windows', 'docker'],
    custom_labels: [],
    max_concurrency: 4,
    active_jobs: 4,
    last_seen_at: NOW - 9e3,
    disk_usage: disk(300, 5200, 4100),
    agent_version: AGENT_VERSION_TARGET,
    version_compatible: true,
    draining: false,
    upgrade_phase: null,
    upgrade_error: null,
    cpu_usage: 93,
    memory_usage: 78,
    created_at: NOW - 40 * 86400e3,
    updated_at: NOW - 9e3,
  },
  {
    name: 'build-04',
    log_buffer: {
      bytes: 19e9,
      capacity_bytes: 20e9,
      pending_archives: 1,
      pressured: true,
      last_error: 'archive retry deferred',
      reported_at: NOW - 2 * 3600e3,
    },
    online: false,
    disabled: false,
    system_labels: ['linux', 'docker'],
    custom_labels: [],
    max_concurrency: 4,
    active_jobs: 0,
    last_seen_at: NOW - 2 * 3600e3,
    disk_usage: disk(95, 1100, 640),
    agent_version: version(1, 4, 0),
    version_compatible: true,
    draining: false,
    upgrade_phase: null,
    upgrade_error: null,
    cpu_usage: 12,
    memory_usage: 30,
    created_at: NOW - 50 * 86400e3,
    updated_at: NOW - 2 * 3600e3,
  },
  {
    name: 'build-05',
    online: false,
    disabled: true,
    system_labels: ['macos'],
    custom_labels: [],
    max_concurrency: 2,
    active_jobs: 0,
    last_seen_at: NOW - 12 * 86400e3,
    disk_usage: disk(60, 100, 90),
    agent_version: version(1, 3, 0),
    version_compatible: true,
    draining: false,
    upgrade_phase: null,
    upgrade_error: null,
    cpu_usage: null,
    memory_usage: null,
    created_at: NOW - 70 * 86400e3,
    updated_at: NOW - 12 * 86400e3,
  },
  {
    name: 'build-06',
    online: true,
    disabled: false,
    system_labels: ['linux'],
    custom_labels: [],
    max_concurrency: 2,
    active_jobs: 1,
    last_seen_at: NOW - 11e3,
    disk_usage: disk(140, 700, 520),
    agent_version: version(1, 4, 1),
    version_compatible: true,
    draining: true,
    upgrade_phase: 'downloading',
    upgrade_error: null,
    cpu_usage: 8,
    memory_usage: 22,
    created_at: NOW - 30 * 86400e3,
    updated_at: NOW - 5 * 60e3,
  },
  {
    name: 'build-07',
    online: true,
    disabled: false,
    system_labels: ['linux'],
    custom_labels: [],
    max_concurrency: 4,
    active_jobs: 0,
    last_seen_at: NOW - 30e3,
    disk_usage: disk(210, 3300, 2900),
    agent_version: version(0, 9, 5),
    version_compatible: false,
    draining: false,
    upgrade_phase: null,
    upgrade_error: null,
    cpu_usage: null,
    memory_usage: null,
    created_at: NOW - 80 * 86400e3,
    updated_at: NOW - 30e3,
  },
]

// ---------------------------------------------------------------------------
// 升级包（spec #111，票 #76/B5-T4 契约同形，ADR-0017）：升级页上传/全量/
// 单台在 mock 上走通。包名按 ADR-0010 规范解析（版本 + 目标三元组）；窗口
// 校验（≥ N-1 且 ≤ Server）窗外拒收；全量升级 = 向所有「版本非目标包」的
// 未停用 Agent 下发（target Agent 自排空进入 draining 阶段——ADR-0017 语义
// 演示）。上传/删除/升级指令同步落审计。
// ---------------------------------------------------------------------------

/** Server 版本（窗口上界；fixture Agent 目标版本同源）。 */
export const SERVER_VERSION: VersionDto = AGENT_VERSION_TARGET

/** 版本比较（a < b）。 */
function versionLt(a: VersionDto, b: VersionDto): boolean {
  return a.major !== b.major
    ? a.major < b.major
    : a.minor !== b.minor
      ? a.minor < b.minor
      : a.patch < b.patch
}

/** 版本相等（null 版本永不等于任何版本——从未握手的机器总要升级）。 */
function versionEq(a: VersionDto | null | undefined, b: VersionDto): boolean {
  return (
    a != null && a.major === b.major && a.minor === b.minor && a.patch === b.patch
  )
}

/** N-1 窗口下界（minor 减一；major 差即窗外——v1 语义够用）。 */
function windowFloor(): VersionDto {
  const { major, minor, patch } = SERVER_VERSION
  return minor > 0 ? { major, minor: minor - 1, patch } : { major: major - 1, minor: 0, patch }
}

/** 包名 → 确定性 sha256（十六进制 64 位；演示校验和形态，非真哈希）。 */
function pkgSha(packageName: string): string {
  const rng = mulberry32([...packageName].reduce((s, c) => s + c.charCodeAt(0), 0))
  return Array.from({ length: 64 }, () => '0123456789abcdef'[Math.floor(rng() * 16)]).join('')
}

function pkg(
  name: string,
  version: VersionDto,
  targetOs: string,
  targetArch: string,
  sizeMb: number,
  agoDays: number,
): UpgradePackageResponse {
  return {
    package_name: name,
    version,
    target_os: targetOs,
    target_arch: targetArch,
    size: Math.round(sizeMb * 1e6),
    sha256: pkgSha(name),
    created_at: NOW - agoDays * 86400e3,
  }
}

const UPGRADE_PACKAGES: UpgradePackageResponse[] = [
  pkg('sisyphus-agent-1.5.0-linux-x86_64.tar.gz', version(1, 5, 0), 'linux', 'x86_64', 18.4, 6),
  pkg('sisyphus-agent-1.5.0-linux-aarch64.tar.gz', version(1, 5, 0), 'linux', 'aarch64', 17.1, 6),
  pkg('sisyphus-agent-1.5.0-windows-x86_64.zip', version(1, 5, 0), 'windows', 'x86_64', 19.8, 5),
  pkg('sisyphus-agent-1.4.3-macos-x86_64.tar.gz', version(1, 4, 3), 'macos', 'x86_64', 16.2, 20),
]

/** ADR-0010 包名规范：sisyphus-agent-<ver>-<os>-<arch>.<suffix>。 */
const PKG_NAME_RE =
  /^sisyphus-agent-(\d+)\.(\d+)\.(\d+)-(linux|macos|windows)-(x86_64|aarch64)\.(?:tar\.gz|zip|tar)$/

/** 上传结果：ok（已落包，含解析出的元数据）| name_invalid（422）| window（409）。 */
type UploadPackageResult =
  | { ok: UpgradePackageResponse }
  | { error: 'name_invalid' | 'window' }

/** 上传升级包：文件名解析（版本 + 目标三元组）+ 窗口校验（≥ N-1 且 ≤
 *  Server）+ 落包（同名重传覆盖）。size = 上传字节数。 */
export function uploadUpgradePackage(packageName: string, size: number): UploadPackageResult {
  const m = PKG_NAME_RE.exec(packageName)
  if (m == null) return { error: 'name_invalid' }
  const version = { major: Number(m[1]), minor: Number(m[2]), patch: Number(m[3]) }
  const floor = windowFloor()
  if (versionLt(version, floor) || versionLt(SERVER_VERSION, version)) {
    return { error: 'window' }
  }
  const row: UpgradePackageResponse = {
    package_name: packageName,
    version,
    target_os: m[4] as string,
    target_arch: m[5] as string,
    size,
    sha256: pkgSha(packageName),
    created_at: Date.now(),
  }
  const i = UPGRADE_PACKAGES.findIndex((p) => p.package_name === packageName)
  if (i >= 0) UPGRADE_PACKAGES[i] = row
  else UPGRADE_PACKAGES.push(row)
  return { ok: row }
}

/** 删除升级包。返回 false = 不存在（handler 404）。 */
export function deleteUpgradePackage(packageName: string): boolean {
  const i = UPGRADE_PACKAGES.findIndex((p) => p.package_name === packageName)
  if (i < 0) return false
  UPGRADE_PACKAGES.splice(i, 1)
  return true
}

/** Agent 收到升级指令的 mock 落定（ADR-0017：Agent 侧自排空 → 下载 → …）：
 *  排空置位 + 阶段登记 draining（后续阶段演示由人工重载体验，mock 不模拟
 *  异步推进）。 */
function applyUpgrade(agent: AgentResponse): void {
  agent.draining = true
  agent.upgrade_phase = 'draining'
  agent.upgrade_error = null
  agent.updated_at = Date.now()
}

/** 全量升级（server upgrade_all 同形）：跳过停用与已在目标版本者，其余
 *  下发（issued）并落 draining。返回 summary + 下发目标名（审计 detail 用）。 */
export function upgradeAllAgents(
  pkgRow: UpgradePackageResponse,
): { issued: number; skipped: number; targets: string[] } {
  let skipped = 0
  const targets: string[] = []
  for (const agent of AGENTS) {
    if (agent.disabled) continue
    if (versionEq(agent.agent_version, pkgRow.version)) {
      skipped += 1
      continue
    }
    applyUpgrade(agent)
    targets.push(agent.name)
  }
  return { issued: targets.length, skipped, targets }
}

/** 单台升级（server upgrade_one 同形）：返回落定后的 Agent | 'already'
 *  （已在目标版本，409）| null（Agent 不存在）。 */
export function upgradeOneAgent(
  name: string,
  pkgRow: UpgradePackageResponse,
): AgentResponse | 'already' | null {
  const agent = AGENTS.find((a) => a.name === name)
  if (agent == null) return null
  if (versionEq(agent.agent_version, pkgRow.version)) return 'already'
  applyUpgrade(agent)
  return agent
}

// 按机器名确定性生成（在线机器经通道往返可达；离线机器 handler 层 409，
// 不会走到这里）。
// ---------------------------------------------------------------------------

/** 某构建机的工作区条目（确定性可复现；按名散列出 0–3 条）。 */
export function workspaceEntriesOf(agentName: string): WorkspaceEntry[] {
  const rng = mulberry32([...agentName].reduce((s, c) => s + c.charCodeAt(0), 0))
  const jobs: [string, string][] = [
    ['web-app', 'main'],
    ['api-gateway', 'release'],
    ['core', 'main'],
  ]
  const count = Math.floor(rng() * 4)
  const fallback: [string, string] = ['web-app', 'main']
  return Array.from({ length: count }, (_, i) => {
    const [pipeline, job] = jobs[Math.floor(rng() * jobs.length)] ?? fallback
    return {
      pipeline,
      job: `${job}-${Math.floor(rng() * 20) + 1}`,
      path: `/var/lib/sisyphus/workspaces/${agentName}/${pipeline}/${job}-${i + 1}`,
      last_used_at_ms: NOW - Math.floor(rng() * 3 * 86400e3),
    }
  })
}

/** 某构建机的缓存条目（同上确定性散列）。 */
export function cacheEntriesOf(agentName: string): CacheEntry[] {
  const rng = mulberry32([...agentName].reduce((s, c) => s + c.charCodeAt(0) * 7, 0))
  const pipelines = ['web-app/main', 'api-gateway/release'] as const
  const count = Math.floor(rng() * 3)
  return Array.from({ length: count }, (_, i) => {
    const pipeline: string = pipelines[Math.floor(rng() * pipelines.length)] ?? pipelines[0]
    return {
      key: `cargo-registry-${pipeline}-${i + 1}-a1b2c3d4`,
      pipeline,
      size_bytes: Math.floor(rng() * 1800 + 120) * 1e6,
      last_used_at_ms: NOW - Math.floor(rng() * 7 * 86400e3),
    }
  })
}

export function listAgents(): readonly AgentResponse[] { return structuredClone(AGENTS) }
export function findAgent(name: string) { return structuredClone(AGENTS.find(agent => agent.name === name)) }
export function appendAgent(agent: AgentResponse) { AGENTS.push(agent) }

/** Agent mutations stay with their fixture owner, including disable side effects. */
export function patchAgent(name: string, patch: PatchAgentRequest): AgentResponse | null {
  const agent = AGENTS.find(agent => agent.name === name)
  if (agent == null) return null
  if (patch.disabled != null) {
    agent.disabled = patch.disabled
    if (patch.disabled) {
      agent.online = false
      agent.active_jobs = 0
    }
  }
  if (patch.max_concurrency != null) agent.max_concurrency = patch.max_concurrency
  if (patch.custom_labels != null) agent.custom_labels = [...patch.custom_labels]
  agent.updated_at = Date.now()
  return structuredClone(agent)
}
/** Engine lifecycle changes slots through the Agent owner. */
export function adjustAgentLoad(agentId: number | null, delta: number): void {
  if (agentId == null) return
  // Engine synthetic IDs identify the seeded Agent order; HTTP Agent DTOs have no id.
  const agent = AGENTS[agentId - 1]
  if (agent == null) return
  agent.active_jobs = Math.max(0, agent.active_jobs + delta)
}
export function listUpgradePackages(): readonly UpgradePackageResponse[] { return UPGRADE_PACKAGES }
export function findUpgradePackage(name: string) { return UPGRADE_PACKAGES.find(pkg => pkg.package_name === name) }

const resetAgents = collectionReset(AGENTS)
const resetPackages = collectionReset(UPGRADE_PACKAGES)
export function resetAgentFixtures() {
  resetAgents()
  resetPackages()
}
