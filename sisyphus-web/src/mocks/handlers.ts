// ADR-0024: browser demo and Vitest share the single network construction seam.
import { createMockPolicy, jsonError, validationError } from './policy'
import { createHandlerRegistry } from './registry'
import { createAuthHandlers } from './adapters/auth'
import { createProjectHandlers } from './adapters/projects'
import { createAgentHandlers } from './adapters/agents'
import { createAdminHandlers } from './adapters/admin'
import { createSettingsHandlers } from './adapters/settings'
import { createOverviewHandlers } from './adapters/overview'
import { createArtifactHandlers, createBuildStorageState } from './adapters/artifacts'
import { createPipelineBuildHandlers } from './adapters/pipelineBuilds'
import { authFixtures } from './fixtures/users.capabilities'
import { isGlobalAdmin } from './fixtures/users'
import { projectFixtures } from './fixtures/projects.capabilities'
import { agentFixtures } from './fixtures/agents.capabilities'
import { adminFixtures } from './fixtures/admin.capabilities'
import { artifactFixtures } from './fixtures/artifacts.capabilities'
import { pipelineBuildFixtures } from './fixtures/pipelines.capabilities'
import { storageCandidate } from './buildStorage'
import { mergedSummaries, mergedBuildDetail, mergedBuildArtifacts } from './buildComposition'

export const SESSION_COOKIE = 'sisyphus_mock_session'
export interface MockHandlerOptions {
  /** Browser: validate session cookies. Node component tests: direct access. */
  authEnforced: boolean
  /** Browser demo starts with S3; node defaults to local storage. */
  demo?: boolean
}
const policy = createMockPolicy({
  sessionCookie: SESSION_COOKIE,
  isGlobalAdmin,
  projectExists: (name) => projectFixtures.findProject(name) != null,
  projectRoleOf: projectFixtures.projectRoleOf,
})

export function createHandlers(options: MockHandlerOptions) {
  const sessions = new Set<string>()
  const storage = createBuildStorageState(options, artifactFixtures.demoS3Backend)
  const state = { setupReady: false, setupStarted: false, setupBackend: 'unselected' as 'unselected' | 'sqlite' | 'postgresql', setupFailed: false, setupPostgres: { host: '', port: 5432, database: '', username: '', password: '', tls: 'verify-full', ca_path: '' }, setupAuthorized: false, setupCompleted: false }
  const { sessionUser, projectAdminGuard, globalAdminGuard } = policy
  const guard = (request: Request) => policy.guard(options.authEnforced, request)
  const isErrorFixture = (name: string) => name === 'error-demo'
  return createHandlerRegistry({
    auth: Object.values(createAuthHandlers({ options, sessions, sessionUser, jsonError, sessionCookie: SESSION_COOKIE, state, fixtures: authFixtures, initialization: { storage, storageCandidate } })),
    projects: Object.values(createProjectHandlers({ fixtures: projectFixtures, sessionUser, guard, jsonError, validationError, globalAdminGuard, projectAdminGuard, isErrorFixture, mergedSummaries })),
    agents: Object.values(createAgentHandlers({ fixtures: agentFixtures, guard })),
    admin: Object.values(createAdminHandlers({ fixtures: adminFixtures, guard, globalAdminGuard, sessionUser })),
    artifacts: Object.values(createArtifactHandlers({ options, fixtures: artifactFixtures, storage, guard, globalAdminGuard, projectAdminGuard, sessionUser, isErrorFixture, storageCandidate, buildDetail: mergedBuildDetail, buildArtifacts: mergedBuildArtifacts })),
    pipelines: Object.values(createPipelineBuildHandlers({ fixtures: pipelineBuildFixtures, guard, sessionUser, projectAdminGuard, isErrorFixture })),
    config: Object.values(createSettingsHandlers({ fixtures: adminFixtures, guard, globalAdminGuard, sessionUser })),
    overview: Object.values(createOverviewHandlers(guard)),
  }).compose()
}
