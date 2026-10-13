#!/usr/bin/env node
// Headless 冒烟（票 B4-T9 / #71 AC）：构建产物 + 预览端口点击走通 15 条主路径（工作台/项目库/流水线/构建机 + 详情/管理页 + 404 认证面）。
//
// 形态基准：原型 `prototype/web-ui-ia` 分支 `web/scripts/smoke.mjs`（playwright
// + 预览端口点击）。本脚本是其真实前端版：`vite preview` 伺服 `dist/` 构建产物，
// playwright 在真实浏览器里驱动 SPA——测的是「构建产物在真实浏览器里能启动、
// 15 条路由能解析渲染、i18n 能切、无运行期崩溃」，这是 vitest（jsdom、源码
// 变换）覆盖不到的构建/路由/历史 API 面。
//
// 后端由 playwright `page.route` 在浏览器侧拦截 `/api/v1/**` 注入 mock（替代
// 原型的 data-mock 层）：不拉真后端——smoke 的职责是浏览器渲染面，数据往返由
// Rust `web_handshake.rs` 进程内 oneshot 兜底（那条缝守「不起 socket/进程」
// 纪律；本冒烟为真实浏览器驱动，起预览端口与浏览器进程是原型同款形态）。两个
// 上下文：
//   - authed：mock `/auth/me`→admin、`/auth/setup-status`→false（引导已完成），
//     走 15 条受保护/公开路由（含 /agents→/machines 重定向 + 404 认证面），断言顶栏标题或页内 h1 渲染。
//   - guest：mock `/auth/me`→401（未登录）、`/auth/setup-status`→true（需引导），
//     走受保护页触发守卫 setup-needed 重定向到 `/setup`，断言引导页渲染；
//     另直访 `/login` 断言登录表单渲染。
//
// 用法：先 `npm run build`（产物进 dist/），再 `npm run smoke`。
// CI：`npm run build` 后接 `npm run smoke`（见 .github/workflows/ci.yml）。
// 本地跳过 chromium 下载：`SMOKE_CHROMIUM_EXECUTABLE` 指向系统 Chrome/Edge。

import { existsSync } from 'node:fs'
import { spawn } from 'node:child_process'
import { createRequire } from 'node:module'
import { pathToFileURL } from 'node:url'
import http from 'node:http'
import { setTimeout as sleep } from 'node:timers/promises'

import { chromium } from 'playwright'

const require = createRequire(import.meta.url)
const ROOT = require('path').resolve(import.meta.dirname, '..')
const DIST_INDEX = require('path').join(ROOT, 'dist', 'index.html')
const PORT = 4173
const BASE = `http://localhost:${PORT}`

const results = []
const ok = (name, pass, extra = '') => results.push({ name, pass, extra })

// --- mock 数据（最小可用形态：页标题与主结构能渲染，不测数据细节）----------
const me = { username: 'admin', is_admin: true }
const project = {
  id: 1,
  name: 'demo',
  scm_type: 'git',
  scm_url: 'https://example.com/demo',
  default_branch: 'main',
  pipeline_count: 1,
  effective_role: 'admin',
  created_at: 0,
  updated_at: 0,
}
const agent = {
  name: 'linux-1',
  online: true,
  disabled: false,
  system_labels: ['sisyphus/os=linux'],
  custom_labels: [],
  max_concurrency: 2,
  active_jobs: 0,
  last_seen_at: null,
  disk_usage: null,
  created_at: 0,
  updated_at: 0,
}
const pipelineDef = {
  definition: {
    name: 'release',
    parameters: [],
    env: [],
    notification: null,
    stages: [
      {
        name: 'build',
        when: null,
        jobs: [
          {
            name: 'compile',
            exec_env: null,
            labels: ['sisyphus/os=linux'],
            when: null,
            env: [],
            allow_failure: false,
            retry_count: 0,
            timeout_minutes: 0,
            artifact_uploads: [],
            artifact_downloads: [],
            caches: [],
            secrets: [],
            steps: [{ type: 'shell', config: { command: 'echo hi', when: null } }],
          },
        ],
      },
    ],
    revision: null,
  },
  revision: 1,
  operator: 'admin',
  updated_at: 0,
}
export const buildDetail = {
  number: 1,
  pipeline_name: 'release',
  status: 'succeeded',
  trigger: 'manual',
  trigger_by: 'admin',
  attempt: 1,
  started_at: 0,
  finished_at: 1000,
  cancelled_at: null,
  elapsed_ms: 1000,
  stages: [
    {
      index: 0,
      name: 'build',
      jobs: [
        {
          name: 'compile',
          status: 'succeeded',
          attempt: 1,
          started_at: 0,
          finished_at: 1000,
          exit_code: 0,
          allow_failure: false,
          detail: null,
          agent_id: 1,
        },
      ],
    },
  ],
}
const buildList = { items: [], total: 0, page: 1, limit: 20 }
const projectBuilds = {
  items: [{
    number: 1,
    pipeline_name: 'release',
    status: 'succeeded',
    trigger: 'manual',
    trigger_by: 'admin',
    attempt: 1,
    started_at: 0,
    finished_at: 1000,
    cancelled_at: null,
    updated_at: 1000,
  }],
  total: 1,
  page: 1,
  limit: 20,
}

// 流水线清单 + 统计（票 #108 项目详情消费：清单按项目过滤成行，stats 成行
// 成功率/耗时/最近构建徽章；成员/目录面 smoke 既有 mock 直返空）。
const pipelineList = {
  items: [{ project: 'demo', pipeline: 'release', updated_at: 0 }],
  total: 1,
}
export const pipelineStats = {
  window: 20,
  total_builds: 1,
  terminal_count: 1,
  succeeded_count: 1,
  success_rate: 100,
  avg_duration_ms: 1000,
  latest_build: {
    number: 1,
    status: 'succeeded',
    trigger: 'manual',
    started_at: 0,
    finished_at: 1000,
  },
}

// 升级包（升级页表格区渲染用——占位态消除：mock 回非空包，断言包表出现。
// #95 迁移 NDataTable 后包表定位类为 upgrade-packages-table）。
const upgradePackage = {
  package_name: 'sisyphus-agent-0.1.0-linux-x86_64.tar.gz',
  version: { major: 0, minor: 1, patch: 0 },
  target_os: 'linux',
  target_arch: 'x86_64',
  size: 1234,
  sha256: 'deadbeef',
  created_at: 0,
}
// SCM 探测（test-connection 动作用：scm-probe 回 head、scm-branches 回默认分支）。
const scmProbe = { head: 'abc123deadbeef' }
const scmBranches = {
  branches: [
    { name: 'main', head: 'abc123deadbeef' },
    { name: 'dev', head: 'def456' },
  ],
  default_branch: 'main',
}
// 概览快照（overview stat 卡渲染用——全卡真值，无退化态）。
const overviewSnapshot = {
  queue_depth: 0,
  queue_reasons: [],
  agents_online: 1,
  agents_total: 1,
  slots_used: 0,
  slots_total: 2,
  builds_terminal: { succeeded: 1, failed: 0, cancelled: 0, timeout: 0 },
  builds_today: { succeeded: 1, failed: 0, cancelled: 0, timeout: 0 },
  artifact_bytes: 1024,
  log_bytes: 2048,
  alerts: { has_no_match: false, has_offline_agent: false, has_draining_incompatible: false },
  recent_builds: [
    {
      project: 'demo',
      pipeline: 'release',
      number: 1,
      status: 'succeeded',
      trigger: 'manual',
      started_at: 0,
      finished_at: 1000,
    },
  ],
}

/** `/api/v1/**` 拦截器工厂：authed 与 setupNeeded 决定会话和初始化状态。
 *  - authed=true：`/auth/me`→200 admin，`/auth/setup-status`→false（引导已完成，
 *    受保护页守卫不再探测 setup）。
 *  - authed=false（新库）：`/auth/me`→401（未登录），`/auth/setup-status`→true
 *    （引导需要——受保护页守卫据此重定向 `/setup`，
 *    ADR-0010）。 */
export function mockApi(authed, setupNeeded = !authed) {
  return async (route) => {
    const url = new URL(route.request().url())
    const p = url.pathname
    const m = route.request().method()
    const json = (status, body) =>
      route.fulfill({
        status,
        contentType: 'application/json',
        body: JSON.stringify(body),
      })
    if (p === '/api/v1/auth/me') {
      return authed
        ? json(200, me)
        : json(401, { code: 'UNAUTHORIZED', message: 'no session' })
    }
    if (p === '/api/v1/auth/setup-status') {
      return json(200, { setup_needed: setupNeeded })
    }
    if (p === '/api/v1/auth/setup/verify') {
      return json(401, { code: 'SETUP_TOKEN_INVALID', message: 'Invalid Setup Token' })
    }
    if (p === '/api/v1/auth/setup/config') {
      return json(401, { code: 'UNAUTHORIZED', message: 'Setup access required' })
    }
    if (p === '/api/v1/auth/setup/complete') {
      return authed
        ? json(404, { code: 'NOT_FOUND', message: 'setup done' })
        : json(422, {
            code: 'VALIDATION_FAILED',
            message: '凭据输入校验失败',
            detail: { errors: [{ path: 'username', message: 'x' }] },
          })
    }
    if (p === '/api/v1/auth/login' || p === '/api/v1/auth/logout') {
      return json(200, me)
    }
    // SCM 探测（test-connection 动作：scm-probe / scm-branches）。
    if (m === 'POST' && p === '/api/v1/projects/scm-probe') return json(200, scmProbe)
    if (m === 'POST' && p === '/api/v1/projects/scm-branches') return json(200, scmBranches)
    if (m === 'GET') {
      if (p === '/api/v1/projects') return json(200, [project])
      if (p === '/api/v1/pipelines') return json(200, pipelineList)
      if (p === '/api/v1/projects/demo') return json(200, project)
      if (p === '/api/v1/projects/demo/builds') return json(200, projectBuilds)
      if (p === '/api/v1/projects/demo/members') return json(200, [])
      if (p === '/api/v1/projects/demo/secrets') return json(200, [])
      if (p === '/api/v1/projects/demo/pipelines/release') return json(200, pipelineDef)
      if (p === '/api/v1/projects/demo/pipelines/release/stats') return json(200, pipelineStats)
      if (p === '/api/v1/projects/demo/pipelines/release/builds') return json(200, buildList)
      if (p === '/api/v1/projects/demo/pipelines/release/builds/1') return json(200, buildDetail)
      if (p === '/api/v1/agents') return json(200, [agent])
      if (p === '/api/v1/agents/linux-1') return json(200, agent)
      if (p === '/api/v1/upgrade-packages') return json(200, [upgradePackage])
      if (p === '/api/v1/overview') return json(200, overviewSnapshot)
      if (p === '/api/v1/audit') return json(200, [])
      if (p === '/api/v1/users') return json(200, [])
      if (p === '/api/v1/users/directory') return json(200, [])
      if (p === '/api/v1/auth/tokens') return json(200, [])
      if (p === '/api/v1/config/s3') return json(200, {
        configured: false,
        saved: { build_data_backend: 'local', s3: null },
        effective: { build_data_backend: 'local', s3: null },
        restart_required: false, pending_restart: [],
      })
      if (p === '/api/v1/config/instance') return json(200, {
        saved: { registration_enabled: false, metrics_auth: true, runtime: {
          orphan_grace_minutes: 10, poll_interval_minutes: 5, retention_days: 30, log_retention_days: 30,
        } },
        effective: { registration_enabled: false, metrics_auth: true, runtime: {
          orphan_grace_minutes: 10, poll_interval_minutes: 5, retention_days: 30, log_retention_days: 30,
        } },
        restart_required: false,
        pending_restart: [],
      })
      // 兜底：未知 GET 回空数组（页面以空态渲染，不崩）。
      return json(200, [])
    }
    // 兜底：非 GET 回空对象。
    return json(200, {})
  }
}

// --- 预览服务器生命周期 --------------------------------------------------
function startPreview() {
  return new Promise((resolve, reject) => {
    const viteBin = require('path').join(ROOT, 'node_modules', 'vite', 'bin', 'vite.js')
    const child = spawn(process.execPath, [viteBin, 'preview', '--port', '4173', '--strictPort'], {
      cwd: ROOT,
      stdio: 'ignore',
    })
    child.on('error', reject)
    child.on('exit', (code) => {
      // 若仍在等待就绪期间退出，即启动失败。
      reject(new Error(`vite preview 异常退出（code=${code}）`))
    })
    resolve(child)
  })
}

async function waitReady(deadline) {
  for (;;) {
    if (Date.now() > deadline) throw new Error('vite preview 未在 15s 内就绪')
    try {
      await new Promise((resolve, reject) => {
        const req = http.get(`${BASE}/`, (res) => {
          res.resume()
          res.on('end', () => resolve(res.statusCode === 200))
        })
        req.on('error', reject)
        req.setTimeout(1000, () => req.destroy(new Error('timeout')))
      })
      return
    } catch {
      await sleep(250)
    }
  }
}

/** 访问路由并断言首个匹配的 h1 文案（SPA 启动 + 路由守卫 + mock 往返完成）。
 *  pageerror 由各 run* 上下文经 page.on('pageerror') 收集并兜底断言，不在此传入。 */
async function visit(page, path, h1Text, name) {
  try {
    await page.goto(`${BASE}${path}`, { waitUntil: 'domcontentloaded' })
    await page.locator('h1, .app-topbar-title', { hasText: h1Text }).first().waitFor({ timeout: 10000 })
    ok(name, true)
  } catch (err) {
    const body = await page.locator('body').innerText().catch(() => '<unreachable>')
    ok(name, false, `${err.message} | body: ${body.slice(0, 160)}`)
  }
}

async function runAuthed(browser) {
  // 钉中文界面：vue-i18n 的 initialLocale() 先读 localStorage 再读
  // navigator.language（本地系统 Chrome 探出 zh-CN，CI chromium 默认 en-US 探出
  // 英文）——断言文案写死中文，不预置则 CI 全红（页面渲染正常、仅语言不对）。
  // addInitScript 在每页首次脚本执行前注入，先于 i18n 装配读 localStorage。
  const context = await browser.newContext()
  await context.addInitScript(() => {
    window.localStorage.setItem('sisyphus.locale', 'zh-CN')
  })
  const page = await context.newPage()
  const errors = []
  const jsAssets = new Set()
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.endsWith('.js')) jsAssets.add(url.pathname)
  })
  page.on('pageerror', (e) => errors.push(String(e)))
  await context.route('**/api/v1/**', mockApi(true))

  // 15 条主路径（zh-CN 源语言；列表页标题在顶栏，详情页保留页内 h1）——票 #113
  // 收尾：14 条补 404 认证面，覆盖全部页面（含新迁移页与认证面；login/setup
  // 在 runGuest 守）。404 走自定义块断言 NResult 内容（catch-all 路由无 meta.title，
  // 顶栏标题回落应用名「sisyphus」，visit 的 h1/顶栏匹配只能证壳渲染、证不了
  // NotFoundView 内容，故单独断言 .not-found-page + 描述文案）。
  await visit(page, '/', '工作台', 'workbench')
  const authenticatedFirstPaintAssets = [...jsAssets]
  ok(
    'authenticated app shell chunk loads',
    authenticatedFirstPaintAssets.some((path) => path.includes('/assets/AppShell-') && path.endsWith('.js')),
    `requests=${authenticatedFirstPaintAssets.length}; ${authenticatedFirstPaintAssets.join(', ')}`,
  )
  ok(
    'authenticated first paint defers optional shell interactions',
    authenticatedFirstPaintAssets.every((path) =>
      !/\/assets\/(?:UserMenu|MobileNavDrawer)-[^/]+\.js$/.test(path),
    ),
    `requests=${authenticatedFirstPaintAssets.length}; ${authenticatedFirstPaintAssets.join(', ')}`,
  )
  await visit(page, '/pipelines', '流水线', 'pipelines')
  // #219: the built runtime snapshot also renders live facts through the existing
  // REST contracts, both globally and on the project workspace navigation path.
  const statsUrl = '**/api/v1/projects/demo/pipelines/release/stats*'
  const detailUrl = '**/api/v1/projects/demo/pipelines/release/builds/1'
  await page.route(statsUrl, route => route.fulfill({ json: {
    ...pipelineStats, latest_build: { ...pipelineStats.latest_build, status: 'running', finished_at: null },
  } }))
  await page.route(detailUrl, route => route.fulfill({ json: {
    ...buildDetail, status: 'running', finished_at: null,
    stages: buildDetail.stages.map(stage => ({ ...stage, jobs: stage.jobs.map(job => ({ ...job, status: 'running', finished_at: null })) })),
  } }))
  try {
    await page.reload()
    await page.locator('.p-card .badge-live').filter({ hasText: '运行中' }).waitFor({ timeout: 5000 })
    await page.getByTestId('p-card-current-step').filter({ hasText: 'build / compile' }).waitFor({ timeout: 5000 })
    await visit(page, '/projects/demo/pipelines?status=running', 'demo', 'workspace-live-pipelines')
    await page.getByTestId('workspace-pipeline-release').filter({ hasText: '运行中' }).waitFor({ timeout: 5000 })
    ok('global snapshot + project workspace live build', true)
  } catch (err) {
    ok('global snapshot + project workspace live build', false, err.message)
  } finally {
    await page.unroute(statsUrl)
    await page.unroute(detailUrl)
  }
  await visit(page, '/projects', '项目库', 'projects')
  await visit(page, '/projects/demo', 'demo', 'project-detail')
  await visit(page, '/projects/demo/pipelines/release', 'release', 'pipeline-edit')
  await visit(page, '/projects/demo/pipelines/release/builds', '构建历史', 'build-list')
  await visit(
    page,
    '/projects/demo/pipelines/release/builds/1',
    'release #1',
    'build-detail',
  )
  await visit(page, '/machines', '构建机', 'machines')
  await visit(page, '/agents', '构建机', 'agents-redirect')
  await visit(page, '/agents/linux-1', 'linux-1', 'agent-detail')
  await visit(page, '/admin/secrets', '机密', 'admin-secrets')
  await visit(page, '/admin/audit', '审计日志', 'admin-audit')
  await visit(page, '/admin/upgrade', '构建机升级', 'admin-upgrade')
  await visit(page, '/admin/users', '用户', 'admin-users')
  await visit(page, '/admin/settings', '实例设置', 'admin-settings')
  ok('build storage controls render', await page.locator('select[name="storage_backend"]').count() === 1)
  ok('instance settings controls render', await page.locator('input[name="registration_enabled"]').count() === 1 && await page.locator('input[name="metrics_auth"]').count() === 1)

  // 404 认证面（票 #112 / #113）：已登录直访未知路径 → 壳内就地 NResult
  // （catch-all 路由 meta.public，守卫放行；showShell=true → 顶栏 + app-main 内
  // 渲染 NotFoundView）。补全 15 条主路径覆盖全部页面。
  try {
    await page.goto(`${BASE}/no-such-page`, { waitUntil: 'domcontentloaded' })
    await page.locator('.not-found-page').first().waitFor({ timeout: 10000 })
    await page
      .locator('.not-found-page')
      .getByText('抱歉，您访问的页面不存在或已被移除')
      .first()
      .waitFor({ timeout: 5000 })
    ok('not-found 404 renders (in-shell)', true)
  } catch (err) {
    const body = await page.locator('body').innerText().catch(() => '<unreachable>')
    ok('not-found 404 renders (in-shell)', false, `${err.message} | body: ${body.slice(0, 160)}`)
  }

  // 关键动作 1：升级页升级包清单渲染（占位态消除——mock 回非空包，断言包行
  // 出现；#111 定稿设计语言后包表为行式清单 data-testid）。
  try {
    await page.goto(`${BASE}/admin/upgrade`, { waitUntil: 'domcontentloaded' })
    await page.locator('.app-topbar-title', { hasText: '构建机升级' }).first().waitFor({ timeout: 10000 })
    await page
      .locator('[data-testid="upgrade-package-sisyphus-agent-0.1.0-linux-x86_64.tar.gz"]')
      .first()
      .waitFor({ timeout: 5000 })
    ok('admin-upgrade package table renders', true)
  } catch (err) {
    ok('admin-upgrade package table renders', false, err.message)
  }

  // 关键动作 2：项目页测试连接按钮（B5-T3 SCM 真实探测端点已交付）——展开
  // 新建表单 → 填 scm_url → 点测试连接 → 断言 probeMsg（role=status）渲染
  // mock 回的 head + 预填默认分支。
  try {
    await page.goto(`${BASE}/projects`, { waitUntil: 'domcontentloaded' })
    await page.locator('.app-topbar-title', { hasText: '项目库' }).first().waitFor({ timeout: 10000 })
    // 项目页主 CTA 由 App.vue 统一渲染；项目页改为顶栏 CTA 后，
    // 通过 data-testid 保持 smoke 与页面契约同步。
    await page.locator('[data-testid="topbar-cta"]').click()
    // 新建表单默认为无 SCM；先切换到 git，URL/测试连接控件才可用。
    await page.locator('.project-form .n-base-selection').click()
    await page.locator('.n-base-select-option').filter({ hasText: /^git$/ }).click()
    await page.locator('input[name="project-url"]').waitFor({ timeout: 5000 })
    await page.locator('input[name="project-url"]').fill('https://example.com/demo')
    await page.locator('button[name="project-test-connection"]').click()
    await page
      .locator('[role="status"]', { hasText: '连接成功，当前 head：abc123deadbeef' })
      .first()
      .waitFor({ timeout: 5000 })
    await page
      .locator('[role="status"]', { hasText: '已预填默认分支：main' })
      .first()
      .waitFor({ timeout: 5000 })
    ok('projects test-connection renders head + prefilled branch', true)
  } catch (err) {
    const body = await page.locator('body').innerText().catch(() => '<unreachable>')
    ok('projects test-connection renders head + prefilled branch', false, `${err.message} | body: ${body.slice(0, 160)}`)
  }

  // 项目交付工作台四个真实子路由：旧详情深链、筛选查询参数、项目级构建聚合
  // 和设置分区均在构建产物中走一遍；这是页面级 Vitest 之外的路由/懒加载验收。
  try {
    await visit(page, '/projects/demo', 'demo', 'workspace-overview')
    await visit(page, '/projects/demo/pipelines?search=release&status=other', 'demo', 'workspace-pipelines')
    await expectLocation(page, '/projects/demo/pipelines', '?search=release&status=other', 'workspace pipeline filters')
    await page.locator('[data-testid="workspace-pipeline-release"]').waitFor({ timeout: 5000 })
    await page.locator('[data-testid="workspace-tabs"]').getByText('构建').click()
    await page.locator('[data-testid="project-builds"]').waitFor({ timeout: 5000 })
    await expectUrl(page, '/projects/demo/builds', 'workspace builds tab')
    await page.goBack()
    await expectLocation(page, '/projects/demo/pipelines', '?search=release&status=other', 'workspace browser back')
    const buildRequest = page.waitForRequest((request) => {
      const url = new URL(request.url())
      return url.pathname === '/api/v1/projects/demo/builds'
        && url.searchParams.get('page') === '2'
        && url.searchParams.get('pipeline') === 'release'
        && url.searchParams.get('status') === 'succeeded'
    })
    await page.goto(`${BASE}/projects/demo/builds?page=2&pipeline=release&status=succeeded`, { waitUntil: 'domcontentloaded' })
    await buildRequest
    await page.locator('[data-testid="project-builds"]').waitFor({ timeout: 5000 })
    await expectLocation(page, '/projects/demo/builds', '?page=2&pipeline=release&status=succeeded', 'workspace build filters')
    await page.locator('[data-testid="workspace-tabs"]').getByText('设置').click()
    await page.locator('[data-testid="project-settings"]').waitFor({ timeout: 5000 })
    await expectUrl(page, '/projects/demo/settings', 'workspace settings tab')
    ok('project workspace routes + browser history', true)
  } catch (err) {
    const body = await page.locator('body').innerText().catch(() => '<unreachable>')
    ok('project workspace routes + browser history', false, `${err.message} | body: ${body.slice(0, 200)}`)
  }

  // 退化标注消除巡检（B5-T9 AC：关键页面不再有退化标注）。B5-T3/T4/T7 已移除
  // 运行态退化（overview 退化卡 / 升级页占位态 / testConnectionUnavailable）；
  // 此巡检为回归护栏——断言概览页渲染真实 stat 卡（非退化态、无 loadError）。
  // 升级页占位态消除由动作 1（升级包表渲染）守、测试连接由动作 2 守。
  try {
    await page.goto(`${BASE}/`, { waitUntil: 'domcontentloaded' })
    await page.locator('.app-topbar-title', { hasText: '工作台' }).first().waitFor({ timeout: 10000 })
    await page.locator('.metric-card').first().waitFor({ timeout: 5000 })
    const cardCount = await page.locator('.metric-card').count()
    const hasError = await page.locator('[data-testid="overview-error"]').count()
    ok(
      'overview no-degradation (real stat cards, no error)',
      cardCount > 0 && hasError === 0,
      `cards=${cardCount} error=${hasError}`,
    )
  } catch (err) {
    ok('overview no-degradation (real stat cards, no error)', false, err.message)
  }

  // i18n 即时切换：用户卡菜单（票 #104 起「语言」收进二级子菜单，顶栏开关
  // 已废）—— 工作台 → English → 工作台。叶子选项须精确文本匹配：子菜单 DOM
  // 嵌在父选项内，父行文本包含子项文本，hasText 模糊匹配会命中父行点不开。
  try {
    await page.goto(`${BASE}/`, { waitUntil: 'domcontentloaded' })
    await page.locator('.app-topbar-title', { hasText: '工作台' }).first().waitFor({ timeout: 10000 })
    await page.locator('.sidebar-user').click()
    await page.locator('.n-dropdown-option').filter({ hasText: /^语言$/ }).first().hover()
    await page.locator('.n-dropdown-option').filter({ hasText: /^English$/ }).first().click()
    await page.locator('.app-topbar-title', { hasText: 'Dashboard' }).first().waitFor({ timeout: 5000 })
    // NDropdown 二级叶子选中后菜单不自动关闭——先关掉再重新点开（否则第二次
    // sidebar-user 点击是「关」而非「开」）。
    await page.keyboard.press('Escape')
    await page.waitForTimeout(300)
    await page.locator('.sidebar-user').click()
    await page.locator('.n-dropdown-option').filter({ hasText: /^Language$/ }).first().hover()
    await page.locator('.n-dropdown-option').filter({ hasText: /^中文$/ }).first().click()
    await page.locator('.app-topbar-title', { hasText: '工作台' }).first().waitFor({ timeout: 5000 })
    ok(
      'desktop user menu chunk loads on first use',
      [...jsAssets].some((path) =>
        /\/assets\/UserMenu-[^/]+\.js$/.test(path),
      ),
      [...jsAssets].join(', '),
    )
    ok('i18n zh→en→zh', true)
  } catch (err) {
    ok('i18n zh→en→zh', false, err.message)
  }

  // 窄屏抽屉只在点击汉堡后加载；加载后导航与账户操作入口仍完整。
  try {
    await page.setViewportSize({ width: 600, height: 900 })
    await page.goto(`${BASE}/`, { waitUntil: 'domcontentloaded' })
    await page.locator('.app-topbar-title', { hasText: '工作台' }).first().waitFor({ timeout: 10000 })
    ok(
      'narrow first paint defers mobile drawer chunk',
      [...jsAssets].every((path) =>
        !/\/assets\/MobileNavDrawer-[^/]+\.js$/.test(path),
      ),
      [...jsAssets].join(', '),
    )
    await page.locator('.app-topbar-left button').click()
    await page.locator('.n-drawer').waitFor({ timeout: 5000 })
    await page.locator('.drawer-nav-item').filter({ hasText: /^项目库$/ }).click()
    await page.locator('.app-topbar-title', { hasText: '项目库' }).first().waitFor({ timeout: 5000 })
    ok(
      'mobile drawer chunk loads on first use',
      [...jsAssets].some((path) =>
        /\/assets\/MobileNavDrawer-[^/]+\.js$/.test(path),
      ),
      [...jsAssets].join(', '),
    )
    await page.locator('.app-topbar-left button').click()
    await page.locator('[data-testid="drawer-prefs"]').click()
    await page.locator('.n-dropdown-option').filter({ hasText: /^主题$/ }).first().hover()
    await page.locator('.n-dropdown-option').filter({ hasText: /^深色$/ }).first().click()
    await page.waitForFunction(() => document.documentElement.dataset.theme === 'dark')
    // Escape 会关闭 NDrawer；等待退出动画完成后重新打开，避免退出点击与卸载竞争。
    await page.keyboard.press('Escape')
    await page.locator('.n-drawer').waitFor({ state: 'hidden', timeout: 5000 })
    await page.locator('.app-topbar-left button').click()
    await page.locator('[data-testid="drawer-logout"]').click()
    await page.locator('input[name="username"]').waitFor({ timeout: 5000 })
    await expectUrl(page, '/login', 'narrow drawer logout')
    ok('narrow drawer navigation remains usable', true)
  } catch (err) {
    ok('narrow drawer navigation remains usable', false, err.message)
  }

  for (const e of errors) ok(`pageerror(authed): ${e.slice(0, 120)}`, false, e)
  await context.close()
}

async function runGuest(browser) {
  const context = await browser.newContext()
  await context.addInitScript(() => {
    window.localStorage.setItem('sisyphus.locale', 'zh-CN')
  })
  const page = await context.newPage()
  const errors = []
  const jsAssets = new Set()
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.endsWith('.js')) jsAssets.add(url.pathname)
  })
  page.on('pageerror', (e) => errors.push(String(e)))
  await context.route('**/api/v1/**', mockApi(false))

  // 引导流：guest 直访受保护页 `/` → 守卫读取 `/auth/setup-status`→true
  // → 重定向 `/setup` → 部署 Token 输入页渲染。
  // 比直接 goto `/setup` 更忠实——实际走 setup-needed 重定向路径。
  try {
    await page.goto(`${BASE}/`, { waitUntil: 'domcontentloaded' })
    await page
      .locator('h1', { hasText: 'sisyphus' })
      .first()
      .waitFor({ timeout: 10000 })
    await expectUrl(page, '/setup', 'setup-needed redirect')
    await page.locator('input[name="setup-token"]').waitFor({ timeout: 5000 })
    ok('setup wizard renders (via redirect)', true)
  } catch (err) {
    ok('setup wizard renders (via redirect)', false, err.message)
  }

  // 升级库已有用户：登录页显示表单，Setup 不再开放。
  try {
    await context.unroute('**/api/v1/**')
    await context.route('**/api/v1/**', mockApi(false, false))
    await page.goto(`${BASE}/login`, { waitUntil: 'domcontentloaded' })
    await page.locator('h1', { hasText: 'sisyphus' }).first().waitFor({ timeout: 10000 })
    await page.locator('input[name="username"]').waitFor({ timeout: 5000 })
    await page.locator('input[name="password"]').waitFor({ timeout: 5000 })
    await page.locator('button[type="submit"]').waitFor({ timeout: 5000 })
    ok('login form renders', true)
  } catch (err) {
    ok('login form renders', false, err.message)
  }

  const protectedChunks = [...jsAssets].filter((path) =>
    /\/assets\/(?:AppShell|OverviewView|PipelinesView|ProjectsView|ProjectWorkspaceView|AgentListView|AgentDetailView|ArtifactRepositoryView|BuildListView|BuildDetailView|PipelineEditorView|SecretsView|AuditView|AgentUpgradeView|UsersView)-[^/]+\.js$/.test(path),
  )
  ok(
    'guest pages defer authenticated chunks',
    protectedChunks.length === 0,
    protectedChunks.join(', '),
  )

  for (const e of errors) ok(`pageerror(guest): ${e.slice(0, 120)}`, false, e)
  await context.close()
}

/** 断言页面 URL 路径（忽略 query；SPA 客户端路由 push 后比对 pathname）。 */
async function expectUrl(page, expectedPath, label) {
  const actual = new URL(page.url()).pathname
  if (actual !== expectedPath) {
    throw new Error(`${label}: 期望路径 ${expectedPath}，实际 ${actual}（完整 ${page.url()}）`)
  }
}

/** 断言 SPA 路由的路径和查询参数；expectUrl 仅用于不带查询的认证跳转。 */
async function expectLocation(page, expectedPath, expectedQuery, label) {
  const actual = new URL(page.url())
  const expected = new URL(`http://smoke${expectedPath}${expectedQuery}`)
  if (actual.pathname !== expected.pathname || actual.search !== expected.search) {
    throw new Error(`${label}: 期望 ${expected.pathname}${expected.search}，实际 ${actual.pathname}${actual.search}`)
  }
}

async function main() {
  if (!existsSync(DIST_INDEX)) {
    console.error(`构建产物缺失：${DIST_INDEX}。请先运行 \`npm run build\`。`)
    process.exit(1)
  }

  let preview = null
  let browser = null
  try {
    preview = await startPreview()
    await waitReady(Date.now() + 15000)
    // 默认用 playwright 内置 chromium（CI 经 `npx playwright install chromium` 装好）。
    // 本地可用 `SMOKE_CHROMIUM_EXECUTABLE` 指向系统 Chrome/Edge 跳过下载。
    const executablePath = process.env.SMOKE_CHROMIUM_EXECUTABLE || undefined
    browser = await chromium.launch({ headless: true, executablePath })
    await runAuthed(browser)
    await runGuest(browser)
  } finally {
    if (browser) await browser.close().catch(() => {})
    if (preview) preview.kill()
  }

  const failed = results.filter((r) => !r.pass)
  console.log(JSON.stringify(results, null, 2))
  process.exit(failed.length ? 1 : 0)
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) main().catch((err) => {
  console.error('smoke 运行失败：', err)
  process.exit(1)
})
