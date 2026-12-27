<script setup lang="ts">
/**
 * Active browser sessions tab panel for `/settings/security`.
 * Displays provider provenance and current-session markers with single/bulk revoke actions.
 */
import { LogOut, Shield } from 'lucide-vue-next';
import type { SessionResponse } from '@/api/security';
import { formatDateTime } from '@/lib/format';

defineProps<{
  sessions: SessionResponse[];
  otherSessionsCount: number;
  loading: boolean;
}>();

const emit = defineEmits<{
  revoke: [session: SessionResponse];
  revokeOthers: [];
}>();
</script>

<template>
  <section class="space-y-3">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <p class="text-xs text-muted">
        Showing active browser sessions for your signed-in account.
      </p>
      <button
        v-if="otherSessionsCount > 0"
        type="button"
        class="btn btn-sm text-err"
        @click="emit('revokeOthers')"
      >
        <LogOut class="h-3.5 w-3.5" />
        <span>Revoke All Other Sessions ({{ otherSessionsCount }})</span>
      </button>
    </div>

    <div class="divide-y divide-border border border-border rounded-ui bg-card">
      <div v-if="!loading && sessions.length === 0" class="py-10 text-center text-xs font-mono text-muted">
        No active sessions found.
      </div>
      <div
        v-for="s in sessions"
        :key="s.id"
        class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2 min-w-0"
      >
        <div class="min-w-0 space-y-0.5 font-mono text-xs">
          <div class="flex flex-wrap items-center gap-2">
            <Shield class="h-3.5 w-3.5 text-accent shrink-0" />
            <span class="text-fg break-all">{{ s.user_agent || 'Browser session' }}</span>
            <span
              v-if="s.auth_provider"
              class="px-1.5 py-0.5 text-[10px] uppercase border border-border bg-obi text-muted rounded-chip"
            >
              {{ s.auth_provider }}
            </span>
            <span v-if="s.is_current" class="px-1.5 py-0.5 text-[10px] uppercase bg-ok-soft text-ok rounded-chip">
              Current
            </span>
          </div>
          <div class="text-muted text-[11px]">
            IP {{ s.ip_address || 'unknown' }} · Expires {{ formatDateTime(s.expires_at) }}
          </div>
        </div>
        <button
          type="button"
          class="btn btn-sm text-err shrink-0"
          @click="emit('revoke', s)"
        >
          Revoke
        </button>
      </div>
    </div>
  </section>
</template>
