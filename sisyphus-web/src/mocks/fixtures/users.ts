import type { UserResponse } from '@/api/types'

import { NOW } from './shared'
import { collectionReset } from './reset'

/** 用户行（含 mock 登录用的明文密码；UserResponse 映射永不带 password）。 */
interface FixtureUser {
  id: number
  username: string
  password: string
  is_admin: boolean
  disabled: boolean
  created_at: number
  updated_at: number
}

const USERS: FixtureUser[] = [
  { id: 1, username: 'admin', password: 'admin123', is_admin: true, disabled: false, created_at: NOW - 120 * 86400e3, updated_at: NOW - 3 * 86400e3 },
  { id: 2, username: 'alice', password: 'alice123', is_admin: false, disabled: false, created_at: NOW - 90 * 86400e3, updated_at: NOW - 6 * 86400e3 },
  { id: 3, username: 'bob', password: 'bob123', is_admin: false, disabled: false, created_at: NOW - 60 * 86400e3, updated_at: NOW - 10 * 86400e3 },
]

// ---------------------------------------------------------------------------
// 用户管理 / PAT（spec #111，票 B2b-T3/T4 契约同形）：管理页两卡在 mock 上
// 走通。PAT 行永不含令牌值——值只在创建响应出现一次（fixture 只记名/时间行，
// 与后端「库里只存 SHA-256」对齐）；禁用用户级联删其全部 PAT（踢线语义）。
// 用户动作（建号/禁用/启用/重置密码/PAT 创建/吊销）同步落审计（ADR-0015
// 闭环，同机密/审计票 #110 纪律）。
// ---------------------------------------------------------------------------

/** 用户清单（server users.rs list 同形：含已禁用、按用户名排序、无密码）。 */
export function listUsers(): UserResponse[] {
  return [...USERS]
    .sort((a, b) => a.username.localeCompare(b.username))
    .map(({ password: _password, ...row }) => row)
}

/** 全局 admin 判定（server policy.rs RequireGlobalAdmin 同形）。 */
export function isGlobalAdmin(username: string): boolean {
  return USERS.find((u) => u.username === username)?.is_admin ?? false
}

/** 用户名合法性（server validate_new_account 同形：1-64 位字母数字或 `_ . -`）。 */
export function validUsername(name: string): boolean {
  return name.length >= 1 && name.length <= 64 && /^[A-Za-z0-9_.-]+$/.test(name)
}

/** 建号（409 冲突由 handler 裁决；此处只管落行）。 */
export function createUser(username: string, password: string, isAdmin: boolean): UserResponse {
  const user: FixtureUser = {
    id: Math.max(...USERS.map((u) => u.id)) + 1,
    username,
    password,
    is_admin: isAdmin,
    disabled: false,
    created_at: Date.now(),
    updated_at: Date.now(),
  }
  USERS.push(user)
  const { password: _password, ...row } = user
  return row
}

/** 禁用/启用（server PATCH 语义：禁用即踢线——session 与 PAT 同删）。返回
 *  null = 用户不存在，`last_enabled_admin` = 不能禁用最后一位仍启用的
 *  全局管理员。 */
export function patchUser(
  name: string,
  disabled: boolean,
): UserResponse | 'last_enabled_admin' | null {
  const user = USERS.find((u) => u.username === name)
  if (user == null) return null
  if (
    disabled &&
    user.is_admin &&
    !user.disabled &&
    USERS.filter((candidate) => candidate.is_admin && !candidate.disabled).length === 1
  ) {
    return 'last_enabled_admin'
  }
  user.disabled = disabled
  user.updated_at = Date.now()
  if (disabled) PATS.set(name, []) // 踢线：PAT 同秒全删（server 同事务级联）
  const { password: _password, ...row } = user
  return row
}

/** 代办重置密码（成功 204 由 handler 裁决）。返回 false = 用户不存在。 */
export function resetUserPassword(name: string, newPassword: string): boolean {
  const user = USERS.find((u) => u.username === name)
  if (user == null) return false
  user.password = newPassword
  user.updated_at = Date.now()
  return true
}

/** PAT 行（无值形态：名/时间/过期——令牌值任何端点不回显）。 */
interface FixturePat {
  id: number
  name: string
  expires_at: number | null
  created_at: number
}

const PATS = new Map<string, FixturePat[]>([
  [
    'admin',
    [
      { id: 1, name: 'ci-deploy', expires_at: null, created_at: NOW - 20 * 86400e3 },
      { id: 2, name: 'nightly-cleanup', expires_at: NOW + 30 * 86400e3, created_at: NOW - 5 * 86400e3 },
    ],
  ],
  ['alice', [{ id: 3, name: 'laptop-cli', expires_at: null, created_at: NOW - 10 * 86400e3 }]],
])

let nextPatId = 4

/** 某用户的 PAT 清单（owner 本人语义由 handler 守卫；值形态不存在）。 */
export function patsOf(user: string): FixturePat[] {
  return structuredClone(PATS.get(user) ?? [])
}

/** 建 PAT 行（handler 生成一次性令牌返回；fixture 只记行）。 */
export function addPat(user: string, name: string, expiresAt: number | null): FixturePat {
  const row: FixturePat = { id: nextPatId++, name, expires_at: expiresAt, created_at: Date.now() }
  const list = PATS.get(user) ?? []
  list.push(row)
  PATS.set(user, list)
  return row
}

/** 吊销 PAT（id + 属主双条件——他人的 id 不命中即 404 同形，不暴露存在性）。 */
export function revokePat(user: string, id: number): FixturePat | null {
  const list = PATS.get(user) ?? []
  const row = list.find((p) => p.id === id)
  if (row == null) return null
  PATS.set(
    user,
    list.filter((p) => p.id !== id),
  )
  return row
}

export function findUser(username: string) { return USERS.find(user => user.username === username) }
export function userDirectory() { return USERS.map(({ id, username }) => ({ id, username })) }

const resetUsers = collectionReset(USERS)
const resetPats = collectionReset(PATS)
export function resetUserFixtures() {
  resetUsers()
  resetPats()
  nextPatId = 4
}
