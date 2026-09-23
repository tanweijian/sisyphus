<script setup lang="ts">
// 应用壳（spec #99：prototype/ 设计稿 1:1 落地）：280px 主题自适应侧栏（Logo +
// 工作台/项目库/流水线/构建机/制品库 五项导航 + 底部用户卡）+ 60px 白顶栏（页面标题 +
// 搜索框/主按钮）+ #F5F5F7 内容区。
//
// - 导航五项（票 #117 四项 + 票 #122 制品库）；管理四页入口收编进用户卡下拉菜单，
//   仅全局 admin 可见，直访 URL 由路由守卫兜底（guards.ts 不变）。
// - 语言切换与三态主题收进用户卡菜单（票 #104 裁定 G3/G4，更替票 #99
//   「语言切换在顶栏」决策）：语言（中文/English）+ 主题（跟随系统/浅色/
//   深色，持久化 localStorage），选项即时生效。
// - 顶栏搜索框（流水线/构建机页）经 `?q=` 查询参数驱动页面过滤（250ms
//   防抖 replace），主按钮走各页既有创建流（`?create=1`）。
// - 窄屏（<768px）侧栏折叠为 NDrawer 抽屉（#87 行为保留）。
// - 未认证或认证面（登录/初始化引导）：无壳居中布局，无壳内开关（主题/语言切换
//   在登录壳不出现）。认证面（login/setup）即便已登录也走无壳——setup 引导在
//   第一步建管理员后即登录，但向导仍未走完，中途不冒侧栏（票 #112「全屏无侧栏
//   形态」首装体验）；404 对未登录走无壳，已登录则在壳内就地展示。

import { computed, defineComponent, h, onBeforeUnmount, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { NAlert, NButton, NDropdown, NIcon, zhCN, enUS, dateZhCN, dateEnUS } from 'naive-ui'
import type { DropdownOption } from 'naive-ui'
import {
  LogOutOutline,
  Menu as MenuIcon,
  LockClosed,
  DocumentText,
  CloudUpload,
  People,
  Language,
  SunnyOutline,
  MoonOutline,
  CheckmarkOutline,
  SettingsOutline,
  SpeedometerOutline,
  FolderOpenOutline,
  HardwareChipOutline,
  CubeOutline,
  CreateOutline,
} from '@vicons/ionicons5'

import { currentLocale, setLocale } from '@/i18n'
import { useAuthStore } from '@/stores/auth'
import { useDarkMode } from '@/composables/useDarkMode'
import { useBreakpoint } from '@/composables/useBreakpoint'
import { useManageableProjects } from '@/composables/useManageableProjects'
import { applyUserMenuKey, buildUserMenuOptions } from '@/utils/userMenu'
import { returnSourceQuery } from '@/utils/returnSource'

const { t } = useI18n()
const route = useRoute()
const router = useRouter()
const auth = useAuthStore()
const {
  isDark,
  theme,
  themeOverrides,
  preference: themePref,
  setPreference: setThemePreference,
} = useDarkMode()
const { isNarrow } = useBreakpoint()

const locale = computed(() => currentLocale())
// Naive UI 组件内建文案（占位符/分页/空态等）跟随应用语言（票 #109 双语收编——
// 此前恒缺省 enUS，zh 界面输入框占位露 "Please Input"）。
const naiveLocale = computed(() => (locale.value === 'zh-CN' ? zhCN : enUS))
const naiveDateLocale = computed(() => (locale.value === 'zh-CN' ? dateZhCN : dateEnUS))
const isAuthed = computed(() => auth.isAuthed)
// 认证面（login/setup）即便已登录也走无壳居中：setup 引导在第一步建管理员
// 后即 login（isAuthed 翻 true），但向导仍未走完——若此时切到 app-shell 会在
// 第二步起冒出深侧栏，破坏「全屏无侧栏形态」首装体验（票 #112）。已登录
// 直访 /login 或 /setup 由路由守卫回首页，此处仅兜住向导中途登录态。
const isBareRoute = computed(() => route.name === 'login' || route.name === 'setup')
const showShell = computed(() => isAuthed.value && !isBareRoute.value)
const isAdmin = computed(() => auth.user?.isAdmin === true)
const username = computed(() => auth.user?.username ?? '')
const creationPermission = useManageableProjects(() => showShell.value && route.name === 'pipelines' ? 'global' : '')
const canCreatePipeline = computed(() => creationPermission.status.value === 'ready' && (isAdmin.value || creationPermission.projects.value.length > 0))
/** 用户名首字符 → 头像（原型形态：渐变圆底 + 首字）。 */
const avatarChar = computed(() => (username.value ? username.value.charAt(0).toUpperCase() : '?'))

const drawerOpen = ref(false)

// ===== 侧栏宽度拖拽（可调宽 + 持久化；窄屏抽屉不适用） =====

const SIDEBAR_WIDTH_KEY = 'sisyphus-sidebar-width'
const SIDEBAR_MIN = 200
const SIDEBAR_MAX = 400
const SIDEBAR_DEFAULT = 316
const SIDEBAR_LEGACY_DEFAULTS = new Set([232, 280, 320])

function readSidebarWidth(): number {
  try {
    const v = Number(localStorage.getItem(SIDEBAR_WIDTH_KEY))
    if (Number.isFinite(v) && v >= SIDEBAR_MIN && v <= SIDEBAR_MAX) {
      const width = Math.round(v)
      // 迁移历代默认值，避免已有浏览器继续使用旧版窄侧栏。
      return SIDEBAR_LEGACY_DEFAULTS.has(width) ? SIDEBAR_DEFAULT : width
    }
  } catch {
    // localStorage 不可用（隐私模式等）：回落默认宽度。
  }
  return SIDEBAR_DEFAULT
}

const sidebarWidth = ref(readSidebarWidth())
const sidebarDragging = ref(false)
const shellStyle = computed<Record<string, string>>(() => ({
  '--sisy-sidebar-width': isNarrow.value ? '0px' : `${sidebarWidth.value}px`,
}))

function persistSidebarWidth(): void {
  try {
    localStorage.setItem(SIDEBAR_WIDTH_KEY, String(sidebarWidth.value))
  } catch {
    // 同上：不可持久化时宽度仅本页生效。
  }
}

let dragStartX = 0
let dragStartWidth = 0

function onResizePointerDown(e: PointerEvent): void {
  dragStartX = e.clientX
  dragStartWidth = sidebarWidth.value
  sidebarDragging.value = true
  window.addEventListener('pointermove', onResizePointerMove)
  window.addEventListener('pointerup', onResizePointerUp)
  document.body.classList.add('sidebar-resizing')
  e.preventDefault()
}

function onResizePointerMove(e: PointerEvent): void {
  sidebarWidth.value = Math.min(
    SIDEBAR_MAX,
    Math.max(SIDEBAR_MIN, Math.round(dragStartWidth + (e.clientX - dragStartX))),
  )
}

function onResizePointerUp(): void {
  sidebarDragging.value = false
  window.removeEventListener('pointermove', onResizePointerMove)
  window.removeEventListener('pointerup', onResizePointerUp)
  document.body.classList.remove('sidebar-resizing')
  persistSidebarWidth()
}

/** 键盘微调（焦点在手柄上：←/→ 每次 16px）。 */
function onResizeKeydown(e: KeyboardEvent): void {
  if (e.key === 'ArrowLeft') {
    sidebarWidth.value = Math.max(SIDEBAR_MIN, sidebarWidth.value - 16)
    persistSidebarWidth()
    e.preventDefault()
  } else if (e.key === 'ArrowRight') {
    sidebarWidth.value = Math.min(SIDEBAR_MAX, sidebarWidth.value + 16)
    persistSidebarWidth()
    e.preventDefault()
  }
}

/** 双击手柄 → 复位默认宽度。 */
function onResizeDblClick(): void {
  sidebarWidth.value = SIDEBAR_DEFAULT
  persistSidebarWidth()
}

onBeforeUnmount(() => {
  window.removeEventListener('pointermove', onResizePointerMove)
  window.removeEventListener('pointerup', onResizePointerUp)
  document.body.classList.remove('sidebar-resizing')
})

// ===== 侧栏导航（五项；详情路由高亮所属主项） =====

type NavKey = 'workbench' | 'projects' | 'pipelines' | 'machines' | 'artifacts'

/** n8n 风格网络图标：左侧入口节点经中间节点分叉到上下节点。 */
const PipelineGraphIcon = defineComponent({
  name: 'PipelineGraphIcon',
  render: () =>
    h('svg', {
      width: 20,
      height: 20,
      viewBox: '0 0 20 20',
      fill: 'none',
      stroke: 'currentColor',
      'stroke-width': 1.7,
      'stroke-linecap': 'round',
      'stroke-linejoin': 'round',
      'aria-hidden': 'true',
    }, [
      h('path', { d: 'M5.7 10h1.1M10.8 10c2.1 0 1.4-5.5 4.1-5.5M10.8 10c2.1 0 1.2 5.5 3.5 5.5' }),
      h('circle', { cx: 3.5, cy: 10, r: 2.2 }),
      h('circle', { cx: 8.8, cy: 10, r: 2.2 }),
      h('circle', { cx: 16.2, cy: 4.5, r: 2.2 }),
      h('circle', { cx: 15.5, cy: 15.5, r: 2.2 }),
    ]),
})

const NAV_ICONS: Record<NavKey, ReturnType<typeof import('vue').defineComponent>> = {
  workbench: SpeedometerOutline,
  projects: FolderOpenOutline,
  pipelines: PipelineGraphIcon,
  machines: HardwareChipOutline,
  artifacts: CubeOutline,
}

const navItems: { key: NavKey; routeName: string; labelKey: string }[] = [
  { key: 'workbench', routeName: 'overview', labelKey: 'nav.workbench' },
  { key: 'projects', routeName: 'projects', labelKey: 'nav.projects' },
  { key: 'pipelines', routeName: 'pipelines', labelKey: 'nav.pipelines' },
  { key: 'machines', routeName: 'machines', labelKey: 'nav.machines' },
  { key: 'artifacts', routeName: 'artifacts', labelKey: 'nav.artifacts' },
]

/** 当前路由 → 高亮主项（项目资源归项目库；流水线/构建/编辑器归流水线）。 */
const activeNav = computed<NavKey | ''>(() => {
  switch (route.name) {
    case 'overview':
      return 'workbench'
    case 'projects':
    case 'project-detail':
    case 'project-pipelines':
    case 'project-builds':
    case 'project-settings':
      return 'projects'
    case 'pipelines':
    case 'pipeline-edit':
    case 'build-list':
    case 'build-detail':
      return 'pipelines'
    case 'machines':
    case 'agent-detail':
      return 'machines'
    case 'artifacts':
      return 'artifacts'
    default:
      return ''
  }
})

function goNav(name: string): void {
  drawerOpen.value = false
  void router.push({ name })
}

// ===== 用户卡下拉（管理入口 + 语言/主题二级子菜单 + 登出，票 #104 裁定 G3/G4） =====

function renderDropdownIcon(icon: ReturnType<typeof import('vue').defineComponent>) {
  return () => h(NIcon, { component: icon })
}

/** userMenu.ts 纯函数的图标键 → naive-ui 图标渲染（映射单点在壳层）。 */
const ICON_BY_KEY: Record<string, ReturnType<typeof import('vue').defineComponent>> = {
  secrets: LockClosed,
  audit: DocumentText,
  upgrade: CloudUpload,
  users: People,
  language: Language,
  sun: SunnyOutline,
  moon: MoonOutline,
  logout: LogOutOutline,
  check: CheckmarkOutline,
}

const userMenuOptions = computed<DropdownOption[]>(() =>
  buildUserMenuOptions(
    {
      isAdmin: isAdmin.value,
      locale: locale.value,
      themePreference: themePref.value,
      labels: {
        adminSecrets: t('routes.adminSecrets'),
        adminAudit: t('routes.adminAudit'),
        adminUpgrade: t('routes.adminUpgrade'),
        adminUsers: t('routes.adminUsers'),
        language: t('app.langLabel'),
        theme: t('app.themeLabel'),
        themeSystem: t('app.themeSystem'),
        themeLight: t('app.themeLight'),
        themeDark: t('app.themeDark'),
        logout: t('auth.logout'),
      },
    },
    (key) => {
      const icon = ICON_BY_KEY[key]
      return icon == null ? undefined : renderDropdownIcon(icon)
    },
  ),
)

function handleUserMenuSelect(key: string): void {
  applyUserMenuKey(key, {
    setLocale,
    setThemePreference: setThemePreference,
    navigate: (name) => void router.push({ name }),
    logout: () => void signOut(),
  })
}

async function signOut(): Promise<void> {
  drawerOpen.value = false
  await auth.logout()
  await router.replace({ name: 'login' })
}

// ===== 顶栏 =====

/** 顶栏标题 = 路由 meta.title（i18n 键）；公开/404 页回落应用名。 */
const titleText = computed(() => {
  const key = route.meta.title
  return typeof key === 'string' ? t(key) : t('app.name')
})

/** 搜索框出现在项目、流水线、构建机三张列表页的顶栏。 */
const showSearch = computed(() =>
  route.name === 'projects' || route.name === 'pipelines' || route.name === 'machines',
)
const showBuildListEdit = computed(() => route.name === 'build-list')

const searchQuery = ref(typeof route.query.q === 'string' ? route.query.q : '')
let searchTimer: ReturnType<typeof setTimeout> | undefined

function onSearchInput(value: string): void {
  searchQuery.value = value
  clearTimeout(searchTimer)
  searchTimer = setTimeout(() => {
    void router.replace({
      query: { ...route.query, q: value === '' ? undefined : value },
    })
  }, 250)
}

// 浏览器后退/外部改参时回填输入框。
watch(
  () => route.query.q,
  (q) => {
    const s = typeof q === 'string' ? q : ''
    if (s !== searchQuery.value) searchQuery.value = s
  },
)

/** 主按钮：流水线页 → 原地打开新建流水线选择器；构建机页 → 接入构建机
 *  （Agent 管理面全局 admin 专属，非 admin 不渲染）。 */
const ctaLabel = computed(() => {
  if (route.name === 'pipelines' && canCreatePipeline.value) return t('plines.newPipeline')
  if (route.name === 'projects' && isAdmin.value) return t('projects.newProject')
  if (route.name === 'machines' && isAdmin.value) return t('agents.accessMachine')
  return ''
})

function onCta(): void {
  if (route.name === 'pipelines' && canCreatePipeline.value) {
    void router.push({ query: { ...route.query, create: '1' } })
    return
  }
  if (route.name === 'projects' && isAdmin.value) {
    void router.push({ query: { ...route.query, create: '1' } })
    return
  }
  if (route.name === 'machines') {
    void router.push({ query: { ...route.query, create: '1' } })
  }
}

function openBuildListEditor(): void {
  if (!showBuildListEdit.value) return
  void router.push({
    name: 'pipeline-edit',
    params: {
      name: String(route.params.name ?? ''),
      pipeline: String(route.params.pipeline ?? ''),
    },
    query: returnSourceQuery(route, router),
  })
}
</script>

<template>
  <n-config-provider
    :theme="theme"
    :theme-overrides="themeOverrides"
    :locale="naiveLocale"
    :date-locale="naiveDateLocale"
  >
    <!-- useMessage 注入源（SetupView/PipelinesView/AgentListView 的 toast 反馈
         依赖此 provider；缺它时 useMessage() 返回 undefined、toast 静默失效）。 -->
    <n-message-provider>
      <!-- 未认证或认证面（登录/初始化引导）：无壳居中布局。认证面即便
           已登录也走无壳——setup 引导中途登录不冒侧栏（票 #112）。 -->
      <template v-if="!showShell">
        <div class="app-bare">
          <main class="app-main">
            <RouterView />
          </main>
        </div>
      </template>

      <template v-else>
        <div class="app-shell" :style="shellStyle">
          <!-- 桌面端主题自适应侧栏（prototype 外壳；宽度可拖拽调整）。 -->
          <aside
            v-if="!isNarrow"
            class="app-sidebar"
            :class="{ dragging: sidebarDragging }"
            :data-theme="isDark ? 'dark' : 'light'"
            :style="{ flex: `0 0 ${sidebarWidth}px`, width: `${sidebarWidth}px` }"
          >
            <div class="sidebar-logo">
              <img
                class="sidebar-logo-image"
                :src="isDark ? '/sisyphus-logo.svg' : '/sisyphus-logo-dark.svg'"
                :alt="t('app.name')"
                width="1360"
                height="180"
              />
            </div>
            <div class="sidebar-divider" aria-hidden="true" />
            <nav class="sidebar-nav">
              <button
                v-for="item in navItems"
                :key="item.key"
                type="button"
                class="nav-item"
                :class="{ active: activeNav === item.key }"
                :data-testid="`nav-${item.key}`"
                @click="goNav(item.routeName)"
              >
                <n-icon :component="NAV_ICONS[item.key]" :size="20" />
                <span>{{ t(item.labelKey) }}</span>
              </button>
            </nav>
            <div class="sidebar-spacer" />
            <n-dropdown
              trigger="click"
              :options="userMenuOptions"
              @select="handleUserMenuSelect"
            >
              <button type="button" class="sidebar-user" data-testid="sidebar-user">
                <span class="user-avatar">{{ avatarChar }}</span>
                <span class="user-meta">
                  <span class="user-name">{{ username }}</span>
                  <span class="user-role">{{ isAdmin ? t('userCard.roleAdmin') : t('userCard.roleMember') }}</span>
                </span>
                <svg width="10" height="10" viewBox="0 0 10 10" fill="none" stroke="currentColor" stroke-width="1.5" xmlns="http://www.w3.org/2000/svg" style="color:#A1A1A6"><path d="M2 3.5 L5 6.5 L8 3.5"/></svg>
              </button>
            </n-dropdown>
            <!-- 拖拽调宽手柄（右缘；双击复位，←/→ 微调）。 -->
            <div
              class="sidebar-resizer"
              role="separator"
              aria-orientation="vertical"
              :aria-valuenow="sidebarWidth"
              :aria-label="t('app.sidebarResize')"
              tabindex="0"
              @pointerdown="onResizePointerDown"
              @dblclick="onResizeDblClick"
              @keydown="onResizeKeydown"
            />
          </aside>

          <div class="app-body">
            <!-- 顶栏：窄屏汉堡 + 标题 + 搜索/主按钮/语言切换。 -->
            <header class="app-topbar">
              <div class="app-topbar-left">
                <n-button v-if="isNarrow" quaternary size="small" @click="drawerOpen = true">
                  <template #icon>
                    <n-icon :component="MenuIcon" />
                  </template>
                </n-button>
                <span class="app-topbar-title">{{ titleText }}</span>
              </div>
              <div class="app-topbar-right">
                <n-button
                  v-if="showBuildListEdit"
                  type="primary"
                  size="small"
                  data-testid="topbar-build-edit"
                  @click="openBuildListEditor"
                >
                  <template #icon>
                    <n-icon :component="CreateOutline" />
                  </template>
                  {{ t('buildList.editPipeline') }}
                </n-button>
                <div v-if="showSearch" class="topbar-search">
                  <svg width="14" height="14" viewBox="0 0 14 14" xmlns="http://www.w3.org/2000/svg"><circle cx="6" cy="6" r="4.5" fill="none" stroke="#86868B" stroke-width="1.5"/><rect x="9.5" y="10.5" width="3.5" height="1.5" rx="0.75" fill="#86868B"/></svg>
                  <input
                    :value="searchQuery"
                    type="text"
                    :placeholder="
                      route.name === 'pipelines'
                        ? t('plines.searchPlaceholder')
                        : route.name === 'machines'
                          ? t('agents.searchPlaceholder')
                          : t('projects.searchPlaceholder')
                    "
                    data-testid="topbar-search"
                    @input="onSearchInput(($event.target as HTMLInputElement).value)"
                  />
                </div>
                <n-button v-if="ctaLabel" type="primary" size="small" data-testid="topbar-cta" @click="onCta">
                  <template #icon>
                    <svg width="12" height="12" viewBox="0 0 12 12" xmlns="http://www.w3.org/2000/svg"><rect x="5.25" y="1" width="1.5" height="10" rx="0.75" fill="currentColor"/><rect x="1" y="5.25" width="10" height="1.5" rx="0.75" fill="currentColor"/></svg>
                  </template>
                  {{ ctaLabel }}
                </n-button>
              </div>
            </header>

            <!-- 窄屏 NDrawer 抽屉导航（主题自适应侧栏同款 + 登出）。 -->
            <n-drawer v-model:show="drawerOpen" :width="240" placement="left">
              <n-drawer-content :title="t('app.name')" closable>
                <nav class="sidebar-nav drawer-nav">
                  <button
                    v-for="item in navItems"
                    :key="item.key"
                    type="button"
                    class="nav-item drawer-nav-item"
                    :class="{ active: activeNav === item.key }"
                    @click="goNav(item.routeName)"
                  >
                    <n-icon :component="NAV_ICONS[item.key]" :size="20" />
                    <span>{{ t(item.labelKey) }}</span>
                  </button>
                </nav>
                <div v-if="isAdmin" class="drawer-admin">
                  <p class="nav-group-label">{{ t('userCard.adminMenu') }}</p>
                  <button
                    v-for="item in [
                      { name: 'admin-secrets', labelKey: 'routes.adminSecrets' },
                      { name: 'admin-audit', labelKey: 'routes.adminAudit' },
                      { name: 'admin-upgrade', labelKey: 'routes.adminUpgrade' },
                      { name: 'admin-users', labelKey: 'routes.adminUsers' },
                    ]"
                    :key="item.name"
                    type="button"
                    class="nav-item drawer-nav-item"
                    @click="goNav(item.name)"
                  >
                    <span>{{ t(item.labelKey) }}</span>
                  </button>
                </div>
                <div class="drawer-user">
                  <span class="user-avatar">{{ avatarChar }}</span>
                  <span class="user-meta">
                    <span class="user-name drawer-user-name">{{ username }}</span>
                    <span class="user-role drawer-user-role">{{ isAdmin ? t('userCard.roleAdmin') : t('userCard.roleMember') }}</span>
                  </span>
                  <!-- 偏好下拉（语言/主题/登出同桌面用户卡菜单，窄屏不丢入口）。 -->
                  <n-dropdown trigger="click" :options="userMenuOptions" @select="handleUserMenuSelect">
                    <button type="button" class="user-logout" data-testid="drawer-prefs" :aria-label="t('app.prefsMenu')">
                      <n-icon :component="SettingsOutline" />
                    </button>
                  </n-dropdown>
                  <button type="button" class="user-logout" data-testid="drawer-logout" @click="signOut">
                    <n-icon :component="LogOutOutline" />
                  </button>
                </div>
              </n-drawer-content>
            </n-drawer>

            <main class="app-main">
              <template v-if="route.name === 'pipelines'">
                <n-alert v-if="creationPermission.status.value === 'error'" type="error" role="alert" data-testid="pipeline-create-permission-error" :title="creationPermission.error.value">
                  <n-button data-testid="pipeline-create-permission-retry" @click="creationPermission.reload">
                    {{ t('plines.retry') }}
                  </n-button>
                </n-alert>
                <n-alert v-else-if="creationPermission.status.value === 'ready' && !canCreatePipeline" type="info" data-testid="pipeline-create-unavailable" :title="t('plines.createProjectsEmpty')">
                  {{ t('plines.createProjectsEmptyHint') }}
                </n-alert>
              </template>
              <RouterView />
            </main>
          </div>
        </div>
      </template>
    </n-message-provider>
  </n-config-provider>
</template>

<style scoped>
/* 顶栏搜索框（prototype 形态：页面底色圆角框 + 放大镜）。 */
.topbar-search {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 220px;
  height: 34px;
  background: var(--sisy-color-bg);
  border-radius: var(--sisy-radius);
  padding: 0 12px;
}

.topbar-search input {
  border: none;
  outline: none;
  background: transparent;
  font-family: inherit;
  font-size: 13px;
  color: var(--sisy-color-text);
  width: 100%;
}

.topbar-search input::placeholder {
  color: var(--sisy-color-text-secondary);
}

/* 抽屉内的导航/用户卡：深色样式在浅色抽屉里取中性变体。 */
.drawer-nav {
  padding: 0;
}

.drawer-nav-item {
  color: var(--sisy-color-text);
}

.drawer-nav-item svg {
  color: var(--sisy-color-primary);
}

.drawer-nav-item:hover,
.drawer-nav-item.active {
  background: var(--sisy-color-bg);
}

.drawer-admin {
  margin-top: 8px;
  border-top: 1px solid var(--sisy-color-border);
}

.drawer-user {
  display: flex;
  align-items: center;
  gap: 10px;
  margin-top: 16px;
  padding-top: 12px;
  border-top: 1px solid var(--sisy-color-border);
}

.drawer-user .user-meta {
  display: flex;
}

.drawer-user-name {
  color: var(--sisy-color-text);
}

.drawer-user-role {
  color: var(--sisy-color-text-secondary);
}

.drawer-user .user-logout {
  color: var(--sisy-color-text-secondary);
}

.drawer-user .user-logout:hover {
  color: var(--sisy-color-text);
  background: var(--sisy-color-bg);
}
</style>
