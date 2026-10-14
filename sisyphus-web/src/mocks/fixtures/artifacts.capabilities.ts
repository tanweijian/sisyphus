import { DEMO_S3_BACKEND } from './shared'
import { findProject, projectRoleOf } from './projects'
import { buildSummaryAt } from './builds'
import { artifactSetsOf, artifactSetOf, deleteArtifactSet, artifactDeletionJobsOf, retryArtifactDeletion, archiveStatusOf, logArchiveBacklog, markLogArchiveLost } from './artifacts'
import { insertAudit } from './admin'

export const artifactFixtures = {
  demoS3Backend: DEMO_S3_BACKEND,
  projectId: (name: string) => findProject(name)?.id ?? 0,
  projectRoleOf,
  buildSummaryAt,
  artifactSetsOf,
  artifactSetOf,
  deleteArtifactSet,
  artifactDeletionJobsOf,
  retryArtifactDeletion,
  insertAudit,
  archiveStatusOf,
  logArchiveBacklog,
  markLogArchiveLost,
}
