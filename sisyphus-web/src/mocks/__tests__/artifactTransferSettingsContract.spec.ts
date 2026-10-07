import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'
import { server } from '@/mocks/node'
import { createHandlers } from '@/mocks/handlers'

const path = '/api/v1/config/artifact-transfer'
const defaults = { single_file_limit: 10737418240, task_limit: 21474836480, multipart_threshold: 104857600, multipart_part_size: 67108864, copy_object_limit: 5368709120, copy_part_size: 536870912 }
const changed = { single_file_limit: 4, task_limit: 6, multipart_threshold: 1, multipart_part_size: 5242880, copy_object_limit: 1, copy_part_size: 5242880 }
function request(method: string, body?: unknown, user?: string) {
  return fetch(path, { method, headers: { 'Content-Type': 'application/json', ...(user ? { 'x-sisyphus-mock-user': user } : {}) }, body: body === undefined ? undefined : JSON.stringify(body) })
}

describe('artifact transfer settings mock contract', () => {
  beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
  afterEach(() => server.resetHandlers())
  afterAll(() => server.close())

  it('requires admin, preserves the active snapshot and rejects invalid combinations without saving', async () => {
    server.use(...createHandlers({ authEnforced: true }))
    for (const method of ['GET', 'PUT']) {
      expect((await request(method, changed)).status).toBe(401)
      expect((await request(method, changed, 'alice')).status).toBe(403)
    }
    await request('PUT', defaults, 'admin')
    const saved = await (await request('PUT', changed, 'admin')).json()
    expect(saved.saved).toEqual(changed)
    expect(saved.effective).toEqual(defaults)
    expect(saved.pending_restart).toEqual(['single_file_limit', 'task_limit', 'multipart_threshold', 'multipart_part_size', 'copy_object_limit', 'copy_part_size'])
    for (const invalid of [null, [], {}, { ...changed, extra: 1 }, { ...changed, single_file_limit: 7 }, { ...changed, task_limit: 0 }, { ...changed, task_limit: 9007199254740992 }, { ...changed, multipart_threshold: 5368709121 }, { ...changed, multipart_part_size: 5242879 }, { ...changed, copy_object_limit: -1 }, { ...changed, copy_part_size: 5368709121 }, { ...changed, single_file_limit: 1.5 }, { ...changed, task_limit: '6' }]) {
      expect((await request('PUT', invalid, 'admin')).status, JSON.stringify(invalid)).toBe(422)
    }
    expect(await (await request('GET', undefined, 'admin')).json()).toEqual(saved)
    const restored = await (await request('PUT', defaults, 'admin')).json()
    expect(restored.restart_required).toBe(false)
    expect(restored.pending_restart).toEqual([])
  })
})
