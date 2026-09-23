// 路由守卫（ADR-0014/0010，票 B4-T1 骨架 + B4-T2 空库判定）：
//
// - `sessionGuard`：会话恢复锚点——导航时若认证态未知，先调 `/auth/me`
//   恢复（SPA 刷新/深链直接命中）；未认证访问受保护页重定向登录（带回跳
//   参数），登录成功回跳原目标（LoginView 消费 `route.query.redirect`）。
//   已登录访问 login/setup 直接回首页（认证面不留空屏）。
// - 初始化判定：guest 访问受保护页 → 经 `GET /auth/setup-status`
//   读取持久状态；需要初始化时先去 `/setup` 引导，
//   初始化已完成才去 `/login`。查询结果缓存；用户显式离开引导页后（dismiss）不再
//   重定向。

import type { NavigationGuardReturn, RouteLocationNormalized } from 'vue-router'

import { useAuthStore } from '@/stores/auth'

/**
 * 守卫函数签名：只消费 `to`（导航目标）。Vue Router 以 (to, from, next)
 * 调用本守卫（参数少的结构兼容），返回值与 `NavigationGuardReturn` 同形态
 * ——显式声明窄签名让测试可直接单参驱动。
 */
export type GuardFn = (to: RouteLocationNormalized) => NavigationGuardReturn | Promise<NavigationGuardReturn>

/** 目标是否公开路由（login / setup / 404 不设认证门槛）。 */
function isPublic(to: RouteLocationNormalized): boolean {
  return to.meta.public === true
}

/**
 * 会话守卫：导航到受保护页前确保认证态已判定；未登录重定向登录页，
 * 带 `redirect` 查询参数供登录成功回跳。未初始化时未登录访问
 * 受保护页先去 `/setup` 引导——否则登录页无账号可登。
 */
export const sessionGuard: GuardFn = async (to) => {
  const auth = useAuthStore()

  // 认证态未知（首次导航 / 刷新）：经 `/auth/me` 恢复（会话恢复锚点）。
  if (auth.status === 'unknown') {
    await auth.restore()
  }

  if (isPublic(to)) {
    // 已登录用户访问 /login 或 /setup：直接回首页（认证面不留空屏）。
    if (auth.isAuthed && (to.name === 'login' || to.name === 'setup')) {
      return { name: 'overview' }
    }
    if (auth.status === 'guest' && (to.name === 'login' || to.name === 'setup')) {
      const setupNeeded = await auth.isSetupNeeded()
      if (to.name === 'login' && setupNeeded) return { name: 'setup' }
      if (to.name === 'setup' && !setupNeeded) return { name: 'login' }
    }
    return true
  }

  if (!auth.isAuthed) {
    // server 不可达（unreachable）时不弹登录：网络不通不是「未登录」，
    // 放行让页面以 NETWORK_ERROR 展示（运维面，非认证面）。
    if (auth.status === 'unreachable') {
      return true
    }
    // 持久状态判定（仅 guest）：需要初始化 → 先去 /setup 引导。
    // 显式离开引导页（dismiss）或查询失败时回落 /login。
    if (await auth.isSetupNeeded()) {
      return { name: 'setup' }
    }
    return {
      name: 'login',
      query: {
        redirect: to.fullPath,
      },
    }
  }

  // 管理区全局 admin 门控（票 B4-T6）：`/admin/*` 仅全局 admin 可见——侧栏
  // 已按 is_admin 隐藏入口，此处对直访 URL 兜底：非全局 admin 回首页（不弹
  // 403 页，与「入口不可见」的语义一致）。仅 authed 到此（unreachable/guest
  // 已在上块提前 return），auth.user 非空。
  if (to.meta.admin === true && !auth.user?.isAdmin) {
    return { name: 'overview' }
  }

  return true
}
