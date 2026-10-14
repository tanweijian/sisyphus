

/** 种子随机（mulberry32）：全量 fixture 确定性可复现。 */
export function mulberry32(seed: number): () => number {
  let a = seed >>> 0
  return () => {
    a |= 0
    a = (a + 0x6d2b79f5) | 0
    let t = Math.imul(a ^ (a >>> 15), 1 | a)
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}

/** fixture 时间基线（模块加载时刻；列表按相对时间展示，无需绝对对齐）。 */
export const NOW = Date.now()

/** demo 制品库共用的脱敏 S3 后端 fixture（浏览器演示与页面测试同源）。 */
export const DEMO_S3_BACKEND = {
  endpoint: 'https://s3.demo.invalid',
  region: 'demo',
  bucket: 'sisyphus-demo',
  prefix: 'artifacts',
  path_style: true,
} as const
