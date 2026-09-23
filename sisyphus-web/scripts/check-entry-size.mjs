import { readFileSync, statSync } from 'node:fs'
import { join } from 'node:path'

const ENTRY_LIMIT_BYTES = 250_000
const html = readFileSync('dist/index.html', 'utf8')
const match = html.match(/src="\/assets\/(index-[^"]+\.js)"/)

if (match == null) {
  console.error('入口体积检查失败：dist/index.html 中未找到 index-*.js')
  process.exit(1)
}

const file = match[1]
const bytes = statSync(join('dist', 'assets', file)).size
const kib = (bytes / 1024).toFixed(2)

console.log(`入口体积：${file} ${bytes} B (${kib} KiB)`)

if (bytes > ENTRY_LIMIT_BYTES) {
  console.error(`入口体积超过上限：${bytes} B > ${ENTRY_LIMIT_BYTES} B`)
  process.exit(1)
}
