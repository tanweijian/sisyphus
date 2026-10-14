import type { BuildStorageView } from '@/api/types'

/** Shared mutable storage capability used by setup and storage adapters. */
export interface BuildStorageState {
  effectiveStorage: BuildStorageView
  savedStorage: BuildStorageView
  savedCredentialsChanged: boolean
}

/** Mock validation stores only public fields and credential state. */
export function storageCandidate(input: unknown, previous: BuildStorageView): { view: BuildStorageView; credentialsChanged: boolean } | null {
  if (typeof input !== 'object' || input === null || Array.isArray(input)) return null
  const body = input as Record<string, unknown>
  if (Object.keys(body).some(key => !['build_data_backend', 's3'].includes(key)) || !['local', 's3'].includes(String(body.build_data_backend))) return null
  const backend = body.build_data_backend as 'local' | 's3'
  if (body.s3 == null) return backend === 'local' ? { view: { build_data_backend: backend, s3: null }, credentialsChanged: previous.s3 != null } : null
  if (typeof body.s3 !== 'object' || Array.isArray(body.s3)) return null
  const s3 = body.s3 as Record<string, unknown>
  if (Object.keys(s3).some(key => !['endpoint', 'region', 'bucket', 'prefix', 'path_style', 'ca_path', 'access_key_id', 'secret_access_key'].includes(key))) return null
  for (const field of ['endpoint', 'region', 'bucket', 'prefix']) if (typeof s3[field] !== 'string') return null
  const region = (s3.region as string).trim()
  const bucket = (s3.bucket as string).trim()
  const prefix = (s3.prefix as string).trim().replace(/^\/+|\/+$/g, '')
  if (!region || region.length > 256 || !bucket || bucket.length > 255 || /[\/\\ ]|\.\./.test(bucket) || /\\|\.\./.test(prefix) || prefix.length > 512 || typeof s3.path_style !== 'boolean') return null
  let endpoint: URL
  try { endpoint = new URL(s3.endpoint as string) } catch { return null }
  if (!['http:', 'https:'].includes(endpoint.protocol) || endpoint.username || endpoint.password || endpoint.search || endpoint.hash) return null
  if (s3.ca_path != null && typeof s3.ca_path !== 'string') return null
  for (const credential of ['access_key_id', 'secret_access_key']) {
    const value = s3[credential]
    if (value != null ? typeof value !== 'string' || !value || value.length > 4096 || /[\r\n]/.test(value) : !previous.s3?.credentials_configured) return null
  }
  return { view: { build_data_backend: backend, s3: {
    endpoint: endpoint.href.replace(/\/$/, ''), region, bucket,
    prefix, path_style: s3.path_style, ca_path: s3.ca_path as string | null ?? null, credentials_configured: true,
  } }, credentialsChanged: s3.access_key_id != null || s3.secret_access_key != null }
}
