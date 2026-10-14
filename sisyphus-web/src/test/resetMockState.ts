import { createHandlers } from '@/mocks/handlers'
import { server } from '@/mocks/node'
import { resetEngine } from '@/mocks/engine'
import { resetUserFixtures } from '@/mocks/fixtures/users'
import { resetProjectFixtures } from '@/mocks/fixtures/projects'
import { resetPipelineFixtures } from '@/mocks/fixtures/pipelines'
import { resetBuildFixtures } from '@/mocks/fixtures/builds'
import { resetAgentFixtures } from '@/mocks/fixtures/agents'
import { resetArtifactFixtures } from '@/mocks/fixtures/artifacts'
import { resetAdminFixtures } from '@/mocks/fixtures/admin'

/** Test lifecycle only: browser demo state persists until reload as before. */
export function resetMockState() {
  resetEngine()
  resetUserFixtures()
  resetProjectFixtures()
  resetPipelineFixtures()
  resetBuildFixtures()
  resetAgentFixtures()
  resetArtifactFixtures()
  resetAdminFixtures()
  // Reconstruct Setup/storage/session closures through the existing entry point.
  server.resetHandlers(...createHandlers({ authEnforced: false }))
}
