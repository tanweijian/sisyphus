// Acceptance evidence for #221. Uses the existing artifact smoke seam (ADR-0024),
// not a product telemetry hook or a second build lifecycle implementation.
// Start two production previews, then pass BEFORE_URL AFTER_URL OUTPUT_JSON.
import { chromium } from 'playwright'
import { writeFile } from 'node:fs/promises'
import { setTimeout as sleep } from 'node:timers/promises'
import { mockApi, pipelineStats, buildDetail } from './smoke.mjs'

const [beforeUrl, afterUrl, output] = process.argv.slice(2)
if (!beforeUrl || !afterUrl || !output) throw new Error('Expected BEFORE_URL AFTER_URL OUTPUT_JSON')
const browser = await chromium.launch({ headless: true, executablePath: process.env.SMOKE_CHROMIUM_EXECUTABLE || undefined })
const results = []
const inventory = Array.from({ length: 20 }, (_, index) => ({ project: 'demo', pipeline: `p${String(index).padStart(2, '0')}`, updated_at: 0 }))
try {
  for (const [revision, base] of [['before', beforeUrl], ['after', afterUrl]]) {
    for (const scope of ['global', 'project']) {
      for (const live of [false, true]) {
        const context = await browser.newContext({ viewport: { width: 1440, height: 900 } })
        try {
          await context.addInitScript(() => {
            localStorage.setItem('sisyphus.locale', 'zh-CN')
            window.__firstUsableRowMs = null
            new MutationObserver(() => {
              if (window.__firstUsableRowMs != null) return
              const rows = document.querySelectorAll('.p-card, .pipeline-row')
              if ([...rows].some(row => /#1/.test(row.textContent) && /成功|运行中|排队中/.test(row.textContent))) {
                window.__firstUsableRowMs = performance.now()
              }
            }).observe(document, { childList: true, subtree: true, characterData: true })
          })
          const page = await context.newPage()
          // Install before app boot so the pre-existing page timers are captured.
          await page.clock.install()
          const errors = []
          page.on('pageerror', error => errors.push(String(error)))
          const requests = []
          let pending = 0
          const fallback = mockApi(true)
          await context.route('**/api/v1/**', async route => {
            const path = new URL(route.request().url()).pathname
            requests.push(path)
            ++pending
            try {
              const statsMatch = path.match(/\/pipelines\/(p\d+)\/stats$/)
              const detailMatch = path.match(/\/pipelines\/(p\d+)\/builds\/1$/)
              const runtime = path === '/api/v1/pipelines' || statsMatch || detailMatch
              // Fixed long-tail stats response for p03; only initial loads are delayed.
              // Poll counts use fulfilled requests + the actual production timer logic.
              if (runtime) await sleep(requests.filter(p => p === path).length === 1 ? (statsMatch?.[1] === 'p03' ? 1200 : 100) : 0)
              let body
              if (path === '/api/v1/pipelines') body = { items: inventory, total: inventory.length }
              else if (statsMatch) {
                const status = live && statsMatch[1] === 'p00' ? 'running' : live && statsMatch[1] === 'p01' ? 'queued' : 'succeeded'
                body = { ...pipelineStats, latest_build: { ...pipelineStats.latest_build, status, finished_at: status === 'succeeded' ? 1000 : null } }
              } else if (detailMatch) body = { ...buildDetail, pipeline_name: detailMatch[1], status: 'running', finished_at: null,
                stages: buildDetail.stages.map(stage => ({ ...stage, jobs: stage.jobs.map(job => ({ ...job, status: 'running', finished_at: null })) })) }
              if (body) await route.fulfill({ json: body })
              else await fallback(route)
            } finally { --pending }
          })
          await page.goto(`${base}${scope === 'global' ? '/pipelines?group=flat' : '/projects/demo/pipelines'}`, { waitUntil: 'domcontentloaded' })
          await page.waitForFunction(() => window.__firstUsableRowMs != null)
          const expected = 21 + (live && (revision === 'after' || scope === 'global') ? 1 : 0)
          const isRuntime = path => path === '/api/v1/pipelines' || /\/pipelines\/p\d+\/(stats|builds\/1)$/.test(path)
          while (requests.filter(isRuntime).length < expected || pending) await sleep(10)
          await page.waitForFunction(() => !document.querySelector('[data-testid="pipelines-skeleton"], [data-testid="pipelines-runtime-status"], [data-testid="project-pipelines-runtime-status"]'))
          const timing = await page.evaluate(() => ({ firstUsableRowMs: Math.round(window.__firstUsableRowMs), initialCompleteMs: Math.round(performance.now()) }))
          const initialRequests = requests.length
          const initialRuntimeRequests = requests.filter(isRuntime).length
          await page.clock.pauseAt(await page.evaluate(() => Date.now() + 100))
          // Sixty five-second ticks = five minutes of visible, unchanged page time.
          for (let tick = 0; tick < 60; ++tick) {
            await page.clock.runFor(5000)
            // A fulfilled stats response resumes the page's promise in a later
            // browser turn, where it may start the optional detail request.
            await sleep(25)
            while (pending) await sleep(10)
            await sleep(25)
            while (pending) await sleep(10)
            // Wait for the row replacement to schedule its next production timeout.
            await page.waitForFunction(() => !document.querySelector('[data-testid="pipelines-runtime-status"], [data-testid="project-pipelines-runtime-status"]'))
          }
          if (errors.length) throw new Error(errors.join('\n'))
          if (live && requests.length === initialRequests) throw new Error('Live scenario did not exercise polling')
          if (!live && requests.length !== initialRequests) throw new Error('Static scenario unexpectedly polled')
          const result = { revision, scope, live, ...timing, initialRequests, initialRuntimeRequests,
            fiveMinutePollingRequests: requests.length - initialRequests,
            pollingByEndpoint: Object.fromEntries([...new Set(requests.slice(initialRequests))].map(path => [path, requests.slice(initialRequests).filter(p => p === path).length])) }
          results.push(result)
          console.log(JSON.stringify(result))
        } finally { await context.close() }
      }
    }
  }
  await writeFile(output, JSON.stringify({ scenario: { pipelines: 20, liveRows: ['p00 running', 'p01 queued'], initialLatencyMs: 100, slowStats: 'p03 1200ms', visiblePollingWindowMs: 300000, clock: 'Playwright accelerated, actual page timers and HTTP requests' }, results }, null, 2) + '\n')
} finally { await browser.close() }
