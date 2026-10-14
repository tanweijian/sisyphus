import { describe, expect, it } from 'vitest'

import {
  createMockPolicy,
  parseOffsetPage,
  paginate,
  paginatePage,
  stableSortByUpdatedAt,
  stableSort,
} from '../policy'

describe('shared mock policy boundaries', () => {
  it('keeps stable ordering when timestamps tie and paginates by offset', () => {
    const rows = [
      { id: 'a', updated_at: 10 },
      { id: 'b', updated_at: 10 },
      { id: 'c', updated_at: 9 },
    ]
    const sorted = stableSortByUpdatedAt(rows, [(left, right) => left.id.localeCompare(right.id)])
    expect(sorted.map((row) => row.id)).toEqual(['a', 'b', 'c'])
    expect(paginate(sorted, { limit: 1, offset: 1 }).map((row) => row.id)).toEqual(['b'])
    expect(paginatePage(sorted, 2, 1).map((row) => row.id)).toEqual(['b'])
    expect(stableSort([{ number: 2 }, { number: 1 }], (left, right) => right.number - left.number).map((row) => row.number)).toEqual([2, 1])
  })

  it('validates shared offset pagination limits', async () => {
    const invalid = parseOffsetPage(new URL('https://example.test/?limit=0'))
    expect(invalid.page).toBeUndefined()
    expect(invalid.error).toBeDefined()
    expect((await invalid.error!.json()).detail.errors[0].path).toBe('limit')
  })

  it('applies the same 404/403 project guard policy to request identities', async () => {
    const policy = createMockPolicy({
      sessionCookie: 'session',
      isGlobalAdmin: (user) => user === 'admin',
      projectExists: (name) => name === 'demo',
      projectRoleOf: (user, name) => (name === 'demo' && user === 'viewer' ? 'viewer' : null),
    })
    const unknown = policy.projectAdminGuard('viewer', 'missing')
    const forbidden = policy.projectAdminGuard('viewer', 'demo')
    expect(unknown?.status).toBe(404)
    expect(forbidden?.status).toBe(403)
    expect(policy.guard(true, new Request('https://example.test'))?.status).toBe(401)
  })
})
