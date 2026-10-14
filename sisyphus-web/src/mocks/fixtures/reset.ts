/** Capture each owner's seed once, restoring fresh copies between test cases. */
export function collectionReset<T>(collection: T[]): () => void
export function collectionReset<K, V>(collection: Map<K, V>): () => void
export function collectionReset(collection: unknown[] | Map<unknown, unknown>) {
  const seed = structuredClone(collection)
  return () => {
    const fresh = structuredClone(seed)
    if (Array.isArray(collection) && Array.isArray(fresh)) {
      collection.splice(0, collection.length, ...fresh)
    } else if (collection instanceof Map && fresh instanceof Map) {
      collection.clear()
      for (const [key, value] of fresh) collection.set(key, value)
    }
  }
}
