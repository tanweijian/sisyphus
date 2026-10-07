import type { ArtifactTransferLimits } from '@/api/types'

/** Field ranges mirror the Server settings contract; values are exact bytes. */
export const artifactTransferFields: { field: keyof ArtifactTransferLimits; min: number; max: number }[] = [
  { field: 'single_file_limit', min: 1, max: 5497558138880 },
  { field: 'task_limit', min: 1, max: Number.MAX_SAFE_INTEGER },
  { field: 'multipart_threshold', min: 1, max: 5368709120 },
  { field: 'multipart_part_size', min: 5242880, max: 5368709120 },
  { field: 'copy_object_limit', min: 1, max: 5368709120 },
  { field: 'copy_part_size', min: 5242880, max: 5368709120 },
]

export const defaultArtifactTransferLimits: ArtifactTransferLimits = {
  single_file_limit: 10737418240,
  task_limit: 21474836480,
  multipart_threshold: 104857600,
  multipart_part_size: 67108864,
  copy_object_limit: 5368709120,
  copy_part_size: 536870912,
}

/** Shared numeric and combination rules for the form and contract mock. */
export function artifactTransferValidationIssues(values: Partial<Record<keyof ArtifactTransferLimits, unknown>>) {
  const issues: { path: keyof ArtifactTransferLimits; message: 'invalidRange' | 'invalidCombination' }[] = artifactTransferFields.flatMap(({ field, min, max }) => {
    const value = values[field]
    return typeof value !== 'number' || !Number.isSafeInteger(value) || value < min || value > max ? [{ path: field, message: 'invalidRange' as const }] : []
  })
  if (typeof values.single_file_limit === 'number' && typeof values.task_limit === 'number' && values.single_file_limit > values.task_limit) issues.push({ path: 'single_file_limit', message: 'invalidCombination' })
  return issues
}
