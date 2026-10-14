// Real browser MSW acceptance. No Playwright API stubs or handler overrides.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { setTimeout as sleep } from 'node:timers/promises'
import { chromium } from 'playwright'

const root = new URL('../', import.meta.url)
const base = 'http://localhost:5174'
const vite = spawn(process.execPath, ['node_modules/vite/bin/vite.js', '--mode', 'demo', '--port', '5174', '--strictPort'], { cwd: root, stdio: 'ignore' })
let browser
try {
  let ready = false
  for (let i = 0; i < 60 && !ready; i++) {
    if (vite.exitCode != null) throw new Error('demo server exited')
    ready = await fetch(base).then(response => response.ok, () => false)
    if (!ready) await sleep(250)
  }
  assert.ok(ready, 'demo server ready')
  browser = await chromium.launch({ headless: true, executablePath: process.env.SMOKE_CHROMIUM_EXECUTABLE || undefined })
  const context = await browser.newContext({ locale: 'zh-CN', viewport: { width: 1440, height: 1000 } })
  await context.addInitScript(() => localStorage.setItem('sisyphus.locale', 'zh-CN'))
  const page = await context.newPage()
  page.setDefaultTimeout(15000)
  const errors = []
  page.on('pageerror', error => errors.push(String(error)))
  const api = async (path) => page.evaluate(async path => {
    const response = await fetch(`/api/v1/${path}`)
    if (!response.ok) throw new Error(`${path}: HTTP ${response.status}`)
    return response.json()
  }, path)

  await page.goto(`${base}/login`)
  await page.locator('input[name="username"]').fill('admin')
  await page.locator('input[name="password"]').fill('admin123')
  await page.locator('button[type="submit"]').click()
  await page.waitForURL(`${base}/`)
  await page.locator('.metric-card').first().waitFor()
  assert.equal((await api('auth/me')).username, 'admin')
  console.log('PASS demo login + session + overview')

  await page.goto(`${base}/projects/web-app/pipelines`)
  await page.getByTestId('workspace-pipeline-release').waitFor()
  assert.ok((await api('projects')).length > 10)
  console.log('PASS demo Project/Pipeline browsing + fixture density')

  await page.goto(`${base}/projects/web-app/pipelines/release/builds/7`)
  await page.getByTestId('trigger-btn').click()
  const triggered = page.waitForResponse(response => response.request().method() === 'POST' && new URL(response.url()).pathname === '/api/v1/projects/web-app/pipelines/release/builds')
  await page.locator('.n-modal').getByRole('button', { name: '触发构建', exact: true }).click()
  const accepted = await (await triggered).json()
  assert.equal(accepted.status, 'queued')
  await page.waitForURL(`${base}/projects/web-app/pipelines/release/builds/${accepted.number}`)
  await page.locator('.build-title-row .badge', { hasText: '运行中' }).waitFor()
  await page.getByTestId('job-log-toggle').first().click()
  await page.locator('.build-log').first().waitFor()
  const buildPath = `projects/web-app/pipelines/release/builds/${accepted.number}`
  const deadline = Date.now() + 90000
  let detail
  do {
    detail = await api(buildPath)
    assert.ok(Date.now() < deadline, 'dynamic Build reached terminal')
    if (detail.status !== 'succeeded') await sleep(500)
  } while (detail.status !== 'succeeded')
  await page.locator('.build-title-row .badge', { hasText: '成功' }).waitFor()
  const artifacts = await api(`${buildPath}/artifacts`)
  assert.deepEqual(artifacts.items.map(item => item.name), ['app-linux-amd64.tar.gz', 'checksums.txt'])
  await page.locator('.artifact-link', { hasText: 'checksums.txt' }).waitFor()
  assert.match(await page.locator('.build-log').first().innerText(), /step|cargo|compile|构建|输出/i)
  console.log('PASS demo queued → running → succeeded + Artifact + live Log')

  await page.goto(`${base}/admin/settings`)
  await page.locator('input[name="registration_enabled"]').check()
  await page.locator('form').first().locator('button[type="submit"]').click()
  await page.getByTestId('restart-required').waitFor()
  const settings = await api('config/instance')
  assert.equal(settings.saved.registration_enabled, true)
  assert.equal(settings.effective.registration_enabled, false)
  console.log('PASS demo instance settings save + pending restart')

  await page.goto(`${base}/admin/users`)
  await page.locator('button[name="user-new"]').click()
  await page.locator('input[name="user-username"]').fill('contract-smoke')
  await page.locator('input[name="user-password"]').fill('smoke-password-sentinel')
  await page.locator('button[name="user-create"]').click()
  await page.getByTestId('user-row-contract-smoke').waitFor()
  const users = await api('users')
  assert.ok(users.some(user => user.username === 'contract-smoke'))
  assert.ok(!JSON.stringify(users).includes('smoke-password-sentinel'))
  assert.ok((await api('audit')).some(event => event.event === 'user_created' && event.detail?.username === 'contract-smoke'))
  console.log('PASS demo admin mutation + redaction + audit')
  assert.deepEqual(errors, [], 'browser page errors')
} finally {
  await browser?.close()
  vite.kill()
}
