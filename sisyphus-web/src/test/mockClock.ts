import { vi } from 'vitest'

/** Let real HTTP/MSW delays settle while advancing the engine's fake clock. */
export async function request<T>(promise: Promise<T>): Promise<T> {
  let settled = false
  void promise.then(() => { settled = true }, () => { settled = true })
  for (let i = 0; i < 200 && !settled; i++) await vi.advanceTimersByTimeAsync(25)
  if (!settled) throw new Error('HTTP request did not settle')
  return promise
}
