import { http } from 'msw'
import { describe, expect, it } from 'vitest'

import { createHandlerRegistry } from '../registry'

describe('mock domain registry', () => {
  it('composes a selected contract domain without duplicating handlers', () => {
    const auth = http.get('/api/auth', () => new Response(null, { status: 204 }))
    const projects = http.get('/api/projects', () => new Response(null, { status: 204 }))
    const registry = createHandlerRegistry({ auth: [auth], projects: [projects] })

    expect(registry.domains()).toEqual(['auth', 'projects'])
    expect(registry.compose('auth')).toEqual([auth])
    expect(registry.compose()).toEqual([auth, projects])
    expect(() => createHandlerRegistry({ auth: [auth, auth] }).compose('auth')).toThrow('重复注册')
    const duplicateRoute = http.get('/api/auth', () => new Response(null, { status: 204 }))
    expect(() => createHandlerRegistry({ auth: [auth, duplicateRoute] }).compose('auth')).toThrow('重复注册 MSW endpoint')
  })
})
