import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'
import { setupServer } from 'msw/node'

import { createHandlers } from '../handlers'

const server = setupServer(...createHandlers({ authEnforced: true }))

describe('shared mock policy through the MSW HTTP seam', () => {
  beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
  afterEach(() => server.resetHandlers())
  afterAll(() => server.close())

  it('keeps authentication and effective project role decisions on the HTTP boundary', async () => {
    const unauthenticated = await fetch('/api/v1/projects/web-app/secrets')
    expect(unauthenticated.status).toBe(401)

    const viewer = await fetch('/api/v1/projects/web-app/secrets', {
      headers: { 'x-sisyphus-mock-user': 'bob' },
    })
    expect(viewer.status).toBe(403)

    const admin = await fetch('/api/v1/projects/web-app/secrets', {
      headers: { 'x-sisyphus-mock-user': 'admin' },
    })
    expect(admin.status).toBe(200)
  })
})
