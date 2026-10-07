import type { RuntimePolicy } from './types'

export const runtimeDefaults: RuntimePolicy = {
  orphan_grace_minutes: 10, poll_interval_minutes: 5, retention_days: 30, log_retention_days: 30,
}
export const runtimeFields = ['orphan_grace_minutes', 'poll_interval_minutes', 'retention_days', 'log_retention_days'] as const
export const runtimeMaximum = (field: keyof RuntimePolicy) => field.endsWith('_days') ? 106751991167 : 153722867280912
export const runtimeMinimum = (field: keyof RuntimePolicy) => field === 'orphan_grace_minutes' ? 0 : 1
export function validRuntimePolicy(policy: RuntimePolicy): boolean {
  return runtimeFields.every(field => Number.isSafeInteger(policy[field]) && policy[field] >= runtimeMinimum(field) && policy[field] <= runtimeMaximum(field))
}
export function validRetentionDays(value: number): boolean {
  return Number.isSafeInteger(value) && value >= 1 && value <= runtimeMaximum('retention_days')
}
