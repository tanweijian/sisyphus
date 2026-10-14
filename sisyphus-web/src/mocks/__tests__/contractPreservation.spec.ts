import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest'
import { setupServer } from 'msw/node'
import { http } from '@/api/http-singleton'
import { createHandlers } from '../handlers'

// Freeze only Date: MSW delays still run on the real clock. This snapshot was
// captured before #228's cleanup, through the same client used by the pages.
vi.hoisted(() => {
  vi.useFakeTimers({ toFake: ['Date'] })
  vi.setSystemTime(new Date('2026-10-14T04:00:00Z'))
})

const server = setupServer(...createHandlers({ authEnforced: false, demo: true }))

describe('public contract preservation across mock cleanup (#228)', () => {
  beforeAll(() => server.listen({ onUnhandledRequest: 'error' }))
  afterAll(() => { server.close(); vi.useRealTimers() })

  it('preserves response projections, fixture matrices, empty states and error payloads', async () => {
    const paths = [
      'auth/me', 'projects', 'projects/web-app', 'projects/web-app/members',
      'projects/web-app/secrets', 'users', 'users/directory', 'auth/tokens',
      'agents', 'upgrade-packages', 'config/instance', 'config/smtp',
      'config/artifact-transfer', 'config/s3', 'projects/empty-repo/pipelines/main/builds',
      'projects/web-app/pipelines/release/stats', 'pipelines', 'projects/web-app/pipelines/main/builds?limit=200',
      ...[4, 5, 6, 7].map(number => `projects/web-app/pipelines/release/builds/${number}/artifact-sets`),
      ...[[10, 'unit-test'], [11, 'compile'], [9, 'lint']].map(([number, job]) =>
        `projects/web-app/pipelines/main/builds/${number}/jobs/${job}/attempts/1/logs/status`),
      'projects/error-demo', 'projects/does-not-exist',
      'projects/web-app/builds?page=0',
    ]
    const responses: Record<string, unknown> = {}
    for (const path of paths) {
      try { responses[path] = await http.get(path) }
      catch (error) {
        const { status, code, message, detail } = error as { status: number; code: string; message: string; detail: unknown }
        responses[path] = { status, code, message, detail }
      }
    }
    expect(responses).toMatchSnapshot()
    expect(JSON.stringify(responses)).not.toMatch(/admin123|alice123|bob123/)
  })
})
