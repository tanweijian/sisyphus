import { http, HttpResponse, delay } from 'msw'
import type { AgentResponse, CreatedAgentResponse } from '@/api/types'
import { jsonError } from '../policy'

export interface AgentFixtures {
  listAgents: () => readonly AgentResponse[]
  findAgent: (name: string) => AgentResponse | undefined
  appendAgent: (agent: AgentResponse) => void
  workspaceEntriesOf: (name: string) => readonly unknown[]
  cacheEntriesOf: (name: string) => readonly unknown[]
}

export interface AgentAdapterContext {
  fixtures: AgentFixtures
  guard: (request: Request) => ReturnType<typeof jsonError> | null
}

function agentNotFound(name: string) {
  return jsonError(404, 'AGENT_NOT_FOUND', `构建机 ${name} 不存在`)
}

function offline(kind: '工作区' | '缓存') {
  return jsonError(409, 'AGENT_OFFLINE', `构建机离线，无法经通道${kind === '工作区' ? '查询工作区' : '查询缓存'}`)
}

/** Agent、工作区和缓存契约的内部 domain adapter。 */
export function createAgentHandlers(ctx: AgentAdapterContext) {
  const { fixtures, guard } = ctx
  return {
    agentCreate: http.post('/api/v1/agents', async ({ request }) => {
      const denied = guard(request)
      if (denied != null) return denied
      await delay(250)
      const body = (await request.json()) as { name?: string; custom_labels?: string[]; max_concurrency?: number }
      const name = body.name?.trim() || `build-${fixtures.listAgents().length + 1}`
      const now = Date.now()
      const agent: AgentResponse = {
        name,
        online: false,
        disabled: false,
        system_labels: ['linux', 'docker'],
        custom_labels: body.custom_labels ?? [],
        max_concurrency: body.max_concurrency ?? 4,
        active_jobs: 0,
        last_seen_at: null,
        disk_usage: null,
        agent_version: null,
        version_compatible: true,
        draining: false,
        upgrade_phase: null,
        upgrade_error: null,
        cpu_usage: null,
        memory_usage: null,
        created_at: now,
        updated_at: now,
      }
      fixtures.appendAgent(agent)
      const alphabet = 'abcdefghijklmnopqrstuvwxyz234567'
      return HttpResponse.json({
        token: `sis_${Array.from({ length: 43 }, () => alphabet[Math.floor(Math.random() * alphabet.length)]).join('')}`,
        register_code: `sisyphus register ${name} --code ${Math.random().toString(36).slice(2, 10).toUpperCase()}`,
        agent,
      } satisfies CreatedAgentResponse, { status: 201 })
    }),

    agentsList: http.get('/api/v1/agents', async ({ request }) => {
      const denied = guard(request)
      if (denied != null) return denied
      await delay(150)
      return HttpResponse.json(fixtures.listAgents())
    }),

    agentDetail: http.get('/api/v1/agents/:name', async ({ request, params }) => {
      const denied = guard(request)
      if (denied != null) return denied
      await delay(150)
      const name = String(params.name)
      const agent = fixtures.findAgent(name)
      return agent == null ? agentNotFound(name) : HttpResponse.json(agent)
    }),

    agentPatch: http.patch('/api/v1/agents/:name', async ({ request, params }) => {
      const denied = guard(request)
      if (denied != null) return denied
      await delay(250)
      const name = String(params.name)
      const agent = fixtures.findAgent(name)
      if (agent == null) return agentNotFound(name)
      const body = (await request.json()) as { disabled?: boolean; max_concurrency?: number; custom_labels?: string[] }
      if (body.disabled != null) {
        agent.disabled = body.disabled
        if (body.disabled) {
          agent.online = false
          agent.active_jobs = 0
        }
      }
      if (body.max_concurrency != null) agent.max_concurrency = body.max_concurrency
      if (body.custom_labels != null) agent.custom_labels = body.custom_labels
      agent.updated_at = Date.now()
      return HttpResponse.json(agent)
    }),

    agentWorkspaceList: http.post('/api/v1/agents/:name/workspace/list', async ({ request, params }) => {
      const denied = guard(request)
      if (denied != null) return denied
      await delay(300)
      const name = String(params.name)
      const agent = fixtures.findAgent(name)
      if (agent == null) return agentNotFound(name)
      if (!agent.online) return offline('工作区')
      return HttpResponse.json({ entries: fixtures.workspaceEntriesOf(agent.name) })
    }),

    agentWorkspaceClean: http.post('/api/v1/agents/:name/workspace/clean', async ({ request, params }) => {
      const denied = guard(request)
      if (denied != null) return denied
      await delay(200)
      const name = String(params.name)
      const agent = fixtures.findAgent(name)
      if (agent == null) return agentNotFound(name)
      if (!agent.online) return offline('工作区')
      return new HttpResponse(null, { status: 202 })
    }),

    agentCacheList: http.post('/api/v1/agents/:name/cache/list', async ({ request, params }) => {
      const denied = guard(request)
      if (denied != null) return denied
      await delay(300)
      const name = String(params.name)
      const agent = fixtures.findAgent(name)
      if (agent == null) return agentNotFound(name)
      if (!agent.online) return offline('缓存')
      return HttpResponse.json({ entries: fixtures.cacheEntriesOf(agent.name) })
    }),

    agentCacheDelete: http.post('/api/v1/agents/:name/cache/delete', async ({ request, params }) => {
      const denied = guard(request)
      if (denied != null) return denied
      await delay(200)
      const name = String(params.name)
      const agent = fixtures.findAgent(name)
      if (agent == null) return agentNotFound(name)
      if (!agent.online) return offline('缓存')
      return new HttpResponse(null, { status: 202 })
    }),
  }
}
