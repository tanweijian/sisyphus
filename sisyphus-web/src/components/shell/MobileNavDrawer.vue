<script setup lang="ts">
import { ref } from 'vue'
import type { Component } from 'vue'
import { useI18n } from 'vue-i18n'
import { NDrawer, NDrawerContent, NIcon } from 'naive-ui'
import { LogOutOutline } from '@vicons/ionicons5'

import UserMenu from './UserMenu.vue'

interface NavItem {
  key: string
  routeName: string
  labelKey: string
  icon: Component
}

defineProps<{
  show: boolean
  navItems: NavItem[]
  activeNav: string
  isAdmin: boolean
  username: string
  avatarChar: string
}>()

const emit = defineEmits<{
  'update:show': [show: boolean]
  navigate: [routeName: string]
  'user-menu-select': [key: string]
  logout: []
}>()

const { t } = useI18n()
const userMenuOpen = ref(false)
</script>

<template>
  <n-drawer
    :show="show"
    :width="240"
    placement="left"
    @update:show="emit('update:show', $event)"
  >
    <n-drawer-content :title="t('app.name')" closable>
      <nav class="sidebar-nav drawer-nav">
        <button
          v-for="item in navItems"
          :key="item.key"
          type="button"
          class="nav-item drawer-nav-item"
          :class="{ active: activeNav === item.key }"
          @click="emit('navigate', item.routeName)"
        >
          <n-icon :component="item.icon" :size="20" />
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
          @click="emit('navigate', item.name)"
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
        <UserMenu
          v-model:show="userMenuOpen"
          variant="icon"
          :is-admin="isAdmin"
          :username="username"
          :avatar-char="avatarChar"
          @select="emit('user-menu-select', $event)"
        />
        <button type="button" class="user-logout" data-testid="drawer-logout" @click="emit('logout')">
          <n-icon :component="LogOutOutline" />
        </button>
      </div>
    </n-drawer-content>
  </n-drawer>
</template>

<style scoped>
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
