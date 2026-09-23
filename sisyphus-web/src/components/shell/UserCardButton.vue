<script setup lang="ts">
import { useI18n } from 'vue-i18n'

defineProps<{
  isAdmin: boolean
  username: string
  avatarChar: string
  busy?: boolean
}>()

const { t } = useI18n()
</script>

<template>
  <button
    type="button"
    class="sidebar-user"
    data-testid="sidebar-user"
    :aria-busy="busy"
  >
    <span class="user-avatar">{{ avatarChar }}</span>
    <span class="user-meta">
      <span class="user-name">{{ username }}</span>
      <span class="user-role">{{ isAdmin ? t('userCard.roleAdmin') : t('userCard.roleMember') }}</span>
    </span>
    <svg width="10" height="10" viewBox="0 0 10 10" fill="none" stroke="currentColor" stroke-width="1.5" xmlns="http://www.w3.org/2000/svg" style="color:#A1A1A6"><path d="M2 3.5 L5 6.5 L8 3.5"/></svg>
  </button>
</template>
