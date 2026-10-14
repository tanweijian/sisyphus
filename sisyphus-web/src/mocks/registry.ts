export type MockContractDomain =
  | 'config'
  | 'auth'
  | 'setup'
  | 'projects'
  | 'pipelines'
  | 'builds'
  | 'artifacts'
  | 'agents'
  | 'secrets'
  | 'upgrades'
  | 'users'
  | 'audit'

export type MockDomainHandlers<T = unknown> = Partial<Record<MockContractDomain, readonly T[]>>

function domainForHandler(name: string): MockContractDomain {
  if (name.startsWith('setup')) return 'setup'
  if (/^(login|logout|me|tokens|token)/.test(name)) return 'auth'
  if (name === 'storageConsistency') return 'artifacts'
  if (name === 'usersDirectory') return 'projects'
  if (/^(upgrade|agentsUpgrade)/.test(name)) return 'upgrades'
  if (/^(smtp|artifactTransfer|instance|s3|storage|logArchive)/.test(name)) return 'config'
  if (/^(pipeline|pipelines)/.test(name)) return 'pipelines'
  if (/^(build|projectBuild|trigger|cancel|rerun|removeBuild)/.test(name)) return 'builds'
  if (/^artifact/.test(name)) return 'artifacts'
  if (/^(agent|agents)/.test(name)) return 'agents'
  if (/^(secret|secrets)/.test(name)) return 'secrets'
  if (/^(user|users)/.test(name)) return 'users'
  if (name === 'auditList') return 'audit'
  return 'projects'
}

/** Group a handler map by contract domain while retaining its route order. */
export function createDomainHandlerRegistry<T>(
  handlers: Readonly<Record<string, T>>,
  ownership: Readonly<Record<string, MockContractDomain>> = {},
) {
  const grouped: MockDomainHandlers<T> = {}
  for (const [name, handler] of Object.entries(handlers)) {
    const domain = ownership[name] ?? domainForHandler(name)
    const existing = (grouped[domain] ?? []) as T[]
    existing.push(handler)
    grouped[domain] = existing
  }
  return createHandlerRegistry(grouped, Object.values(handlers))
}

/**
 * Internal registry for composing handlers by contract domain.
 * Registration rejects duplicate handler object references and composition
 * preserves domain/key order, making API inventory drift deterministic.
 */
export function createHandlerRegistry<T>(
  domains: MockDomainHandlers<T>,
  orderedHandlers?: readonly T[],
) {
  const registered = new Map<MockContractDomain, readonly T[]>()
  for (const [domain, handlers] of Object.entries(domains) as [
    MockContractDomain,
    readonly T[] | undefined,
  ][]) {
    if (handlers == null) continue
    registered.set(domain, [...handlers])
  }

  return {
    domains(): readonly MockContractDomain[] {
      return [...registered.keys()]
    },
    compose(...selected: MockContractDomain[]): T[] {
      if (selected.length === 0 && orderedHandlers != null) {
        const registeredHandlers = new Set<T>()
        const endpoints = new Set<string>()
        for (const handlers of registered.values()) {
          for (const handler of handlers) {
            if (registeredHandlers.has(handler)) {
              throw new Error('重复注册 MSW handler')
            }
            const info = (handler as { info?: { method?: unknown; path?: unknown } }).info
            if (info?.method != null && info.path != null) {
              const endpoint = `${String(info.method).toUpperCase()} ${String(info.path)}`
              if (endpoints.has(endpoint)) throw new Error(`重复注册 MSW endpoint：${endpoint}`)
              endpoints.add(endpoint)
            }
            registeredHandlers.add(handler)
          }
        }
        return [...orderedHandlers]
      }
      const names = selected.length > 0 ? selected : [...registered.keys()]
      const result: T[] = []
      const seen = new Set<T>()
      const endpoints = new Set<string>()
      for (const name of names) {
        for (const handler of registered.get(name) ?? []) {
          if (seen.has(handler)) {
            throw new Error(`重复注册 MSW handler：${name}`)
          }
          const info = (handler as { info?: { method?: unknown; path?: unknown } }).info
          if (info?.method != null && info.path != null) {
            const endpoint = `${String(info.method).toUpperCase()} ${String(info.path)}`
            if (endpoints.has(endpoint)) throw new Error(`重复注册 MSW endpoint：${endpoint}`)
            endpoints.add(endpoint)
          }
          seen.add(handler)
          result.push(handler)
        }
      }
      return result
    },
  }
}
