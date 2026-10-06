// 路由表（ADR-0020 12 页 IA，票 B4-T1 骨架）。
//
// 本票立骨架与守卫语义；页面按页面票落地：概览/项目列表/项目详情（B4-T3）、
// 构建列表/构建详情（B4-T4）、Agent 列表/详情（B4-T5）、管理四页（B4-T6）
// 均已实现；pipeline 混合式编辑器由 B4-T8 落地。路由守卫保证「未认证
// 访问受保护页 → 登录 → 登录成功回跳」闭环 + 管理区全局 admin 门控
// （`meta.admin`，守卫逻辑见 `src/router/guards.ts`）。

import { createRouter, createWebHistory } from 'vue-router'
import type { RouteRecordRaw } from 'vue-router'

import { sessionGuard } from './guards'
import { restoreScrollWhenReady } from '@/utils/returnSource'

const routes: RouteRecordRaw[] = [
  {
    path: '/login',
    name: 'login',
    component: () => import('@/views/LoginView.vue'),
    meta: { public: true },
  },
  {
    // 初始化引导位：未初始化时由只读状态接口引导进入。
    path: '/setup',
    name: 'setup',
    component: () => import('@/views/SetupView.vue'),
    meta: { public: true },
  },
  {
    // 工作台（原型页一，spec #99）。
    path: '/',
    name: 'overview',
    component: () => import('@/views/OverviewView.vue'),
    meta: { title: 'routes.overview' },
  },
  {
    // 流水线（原型页二，spec #99）：跨项目流水线列表（chips + 双视图）。
    path: '/pipelines',
    name: 'pipelines',
    component: () => import('@/views/PipelinesView.vue'),
    meta: { title: 'nav.pipelines' },
  },
  {
    // 构建机（原型页三，spec #99）：Agent 资源表（指标卡 + 徽章/进度条）。
    path: '/machines',
    name: 'machines',
    component: () => import('@/views/AgentListView.vue'),
    meta: { title: 'nav.machines' },
  },
  {
    // 一级制品库（票 #122，ADR-0026）：未配置 S3 时入口仍在，明确不可用。
    path: '/artifacts',
    name: 'artifacts',
    component: () => import('@/views/ArtifactRepositoryView.vue'),
    meta: { title: 'nav.artifacts' },
  },
  {
    // 旧列表入口重定向（深链不断）。
    path: '/agents',
    redirect: { name: 'machines' },
  },
  {
    // 项目库一级入口（复用现有项目列表；流水线新建也从这里选择已有项目）。
    path: '/projects',
    name: 'projects',
    component: () => import('@/views/ProjectsView.vue'),
    meta: { title: 'routes.projects' },
  },
  {
    path: '/projects/:name',
    name: 'project-detail',
    component: () => import('@/views/ProjectWorkspaceView.vue'),
    meta: { title: 'routes.projectDetail' },
  },
  {
    path: '/projects/:name/pipelines',
    name: 'project-pipelines',
    component: () => import('@/views/ProjectWorkspaceView.vue'),
    meta: { title: 'routes.projectPipelines' },
  },
  {
    path: '/projects/:name/builds',
    name: 'project-builds',
    component: () => import('@/views/ProjectWorkspaceView.vue'),
    meta: { title: 'routes.projectBuilds' },
  },
  {
    path: '/projects/:name/settings',
    name: 'project-settings',
    component: () => import('@/views/ProjectWorkspaceView.vue'),
    meta: { title: 'routes.projectSettings' },
  },
  {
    path: '/projects/:name/pipelines/:pipeline',
    name: 'pipeline-edit',
    component: () => import('@/views/PipelineEditorView.vue'),
    meta: { title: 'routes.pipelineEdit' },
  },
  {
    path: '/projects/:name/pipelines/:pipeline/builds',
    name: 'build-list',
    component: () => import('@/views/BuildListView.vue'),
    meta: { title: 'routes.buildList' },
  },
  {
    path: '/projects/:name/pipelines/:pipeline/builds/:number',
    name: 'build-detail',
    component: () => import('@/views/BuildDetailView.vue'),
    meta: { title: 'routes.buildDetail' },
  },
  {
    path: '/agents',
    name: 'agents',
    component: () => import('@/views/AgentListView.vue'),
    meta: { title: 'routes.agents' },
  },
  {
    path: '/agents/:name',
    name: 'agent-detail',
    component: () => import('@/views/AgentDetailView.vue'),
    meta: { title: 'routes.agentDetail' },
  },  {
    path: '/admin/secrets',
    name: 'admin-secrets',
    component: () => import('@/views/SecretsView.vue'),
    meta: { title: 'routes.adminSecrets', admin: true },
  },
  {
    path: '/admin/audit',
    name: 'admin-audit',
    component: () => import('@/views/AuditView.vue'),
    meta: { title: 'routes.adminAudit', admin: true },
  },
  {
    path: '/admin/upgrade',
    name: 'admin-upgrade',
    component: () => import('@/views/AgentUpgradeView.vue'),
    meta: { title: 'routes.adminUpgrade', admin: true },
  },
  {
    path: '/admin/users',
    name: 'admin-users',
    component: () => import('@/views/UsersView.vue'),
    meta: { title: 'routes.adminUsers', admin: true },
  },
  {
    path: '/admin/settings',
    name: 'admin-settings',
    component: () => import('@/views/InstanceSettingsView.vue'),
    meta: { title: 'routes.adminSettings', admin: true },
  },
  {
    path: '/:pathMatch(.*)*',
    name: 'not-found',
    component: () => import('@/views/NotFoundView.vue'),
    meta: { public: true },
  },
]

export const router = createRouter({
  history: createWebHistory(),
  routes,
  scrollBehavior(_to, _from, savedPosition) {
    if (savedPosition) restoreScrollWhenReady(savedPosition.top, router)
    return false
  },
})

// 守卫：会话恢复 + 未认证重定向登录（guards.ts）。
router.beforeEach(sessionGuard)

export default router
