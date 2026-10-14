import type { HttpHandler } from 'msw'

export type MockContractDomain = 'auth' | 'projects' | 'pipelines' | 'agents' | 'artifacts' | 'admin' | 'config' | 'overview'
type MockDomainHandlers = Partial<Record<MockContractDomain, readonly HttpHandler[]>>

/** Explicit ownership, one composed list, no inferred route fallback. */
export function createHandlerRegistry(domains: MockDomainHandlers) {
  const registered = new Map(Object.entries(domains) as [MockContractDomain, readonly HttpHandler[]][])
  return {
    domains(): readonly MockContractDomain[] {
      return [...registered.keys()]
    },
    compose(...selected: MockContractDomain[]): HttpHandler[] {
      const result: HttpHandler[] = []
      const endpoints = new Set<string>()
      for (const domain of selected.length ? selected : registered.keys()) {
        for (const handler of registered.get(domain) ?? []) {
          const endpoint = String(handler.info.method).toUpperCase() + ' ' + String(handler.info.path)
          if (endpoints.has(endpoint)) throw new Error('重复注册 MSW endpoint：' + endpoint)
          endpoints.add(endpoint)
          result.push(handler)
        }
      }
      return result
    },
  }
}
