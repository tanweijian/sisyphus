import { listProjects, appendProject, findProject, projectRoleOf, enqueueProjectDeletion, listProjectDeletionsAndAdvance, retryProjectDeletion, membersOf, unknownMemberOf, replaceMembersOf, isAnyProjectAdmin, updateProject, listSecretsOf, upsertSecret, deleteSecret } from './projects'
import { pipelineCountOf, pipelinesForProject } from './pipelines'
import { userDirectory } from './users'
import { mulberry32 } from './shared'
import { insertAudit } from './admin'

export const projectFixtures = {
  listProjects,
  appendProject,
  findProject,
  projectRoleOf,
  pipelineCountOf,
  pipelinesForProject,
  enqueueProjectDeletion,
  listProjectDeletionsAndAdvance,
  retryProjectDeletion,
  membersOf,
  unknownMemberOf,
  replaceMembersOf,
  isAnyProjectAdmin,
  listUsers: userDirectory,
  mulberry32,
  updateProject,
  listSecretsOf, upsertSecret, deleteSecret, insertAudit,
}
