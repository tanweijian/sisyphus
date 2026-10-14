import { favoritesOf, favoriteResponse, latestBuildOf, addFavorite, removeFavorite, getPipelineDefinition, savePipelineDefinition, pipelineListItemsFor, findPipeline, STATS_WINDOW_DEFAULT, pipelineStatsFrom } from './pipelines'
import { projectRoleOf, findProject } from './projects'
import { cancelFixtureBuild, buildSummaryAt, deleteBuildRecord } from './builds'

export const pipelineBuildFixtures = {
  favoritesOf,
  favoriteResponse,
  latestBuildOf,
  addFavorite,
  removeFavorite,
  projectRoleOf,
  getPipelineDefinition,
  savePipelineDefinition,
  pipelineListItemsFor,
  findPipeline,
  STATS_WINDOW_DEFAULT,
  pipelineStatsFrom,
  cancelFixtureBuild,
  buildSummaryAt,
  deleteBuildRecord,
  projectExists: (project: string) => findProject(project) != null,
}
