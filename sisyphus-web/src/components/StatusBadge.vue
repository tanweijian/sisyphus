<script setup lang="ts">
import { statusBadgeClass } from '@/utils/format'

const props = defineProps<{
  status: string
  label: string
}>()
</script>

<template>
  <span
    class="badge"
    :class="[
      statusBadgeClass(props.status),
      {
        'badge-live': props.status === 'running' || props.status === 'queued',
        'badge-live-running': props.status === 'running',
        'badge-live-queued': props.status === 'queued',
      },
    ]"
  >
    <span v-if="props.status === 'running'" class="status-live-indicator" aria-hidden="true" />
    <svg
      v-else-if="props.status === 'queued'"
      class="status-live-hourglass"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      stroke-width="1.75"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
    >
      <path d="M6 3h12M6 21h12M7 3c0 4 2 6 5 9-3 3-5 5-5 9M17 3c0 4-2 6-5 9 3 3 5 5 5 9" />
    </svg>
    {{ props.label }}
  </span>
</template>

<style scoped>
.status-live-indicator {
  display: inline-block;
  width: 14px;
  height: 14px;
  flex: 0 0 14px;
  border: 2px solid currentColor;
  border-right-color: transparent;
  border-radius: 50%;
  animation: status-badge-spin 0.72s linear infinite;
  will-change: transform;
}

.status-live-hourglass {
  display: block;
  width: 14px;
  height: 14px;
  flex: 0 0 14px;
  animation: status-badge-hourglass 1.6s ease-in-out infinite;
  transform-origin: center;
  will-change: transform, opacity;
}

.badge-live {
  gap: 6px;
}

.badge-live::before {
  animation: status-badge-dot 0.9s ease-in-out infinite;
  will-change: transform, opacity;
}

.badge-live-running {
  animation: status-badge-running 1.4s ease-in-out infinite;
  will-change: box-shadow;
}

.badge-live-queued {
  animation: status-badge-queued 1.8s ease-in-out infinite;
  will-change: box-shadow;
}

@keyframes status-badge-spin {
  to { transform: rotate(360deg); }
}

@keyframes status-badge-dot {
  0%, 100% { opacity: 0.45; transform: scale(0.75); }
  50% { opacity: 1; transform: scale(1.35); }
}

@keyframes status-badge-hourglass {
  0%, 20% { opacity: 0.65; transform: rotate(0deg); }
  50% { opacity: 1; transform: rotate(180deg); }
  80%, 100% { opacity: 0.65; transform: rotate(180deg); }
}

@keyframes status-badge-running {
  0%, 100% { box-shadow: 0 0 0 0 rgba(24, 119, 242, 0); }
  50% { box-shadow: 0 0 0 4px rgba(24, 119, 242, 0.16); }
}

@keyframes status-badge-queued {
  0%, 100% { box-shadow: 0 0 0 0 rgba(24, 119, 242, 0); }
  50% { box-shadow: 0 0 0 3px rgba(24, 119, 242, 0.12); }
}

@media (prefers-reduced-motion: reduce) {
  .status-live-indicator {
    animation-duration: 2.4s;
  }

  .status-live-hourglass {
    animation-duration: 3.2s;
  }

  .badge-live::before {
    animation-duration: 2.8s;
  }

  .badge-live-running,
  .badge-live-queued {
    animation-duration: 3s;
  }
}
</style>
