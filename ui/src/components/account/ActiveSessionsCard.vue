<script setup lang="ts">
import { Laptop, LogOut, Trash2 } from 'lucide-vue-next';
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

function formatDate(iso: string | null | undefined): string {
  if (!iso) return 'Never';
  return formatDateTime(iso);
}
</script>

<template>
  <section class="border border-border bg-card rounded-ui overflow-hidden">
    <div class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-obi px-4 py-3">
      <div class="flex items-center gap-2">
        <Laptop class="h-4 w-4 text-muted" />
        <h2 class="text-xs font-semibold uppercase tracking-wider text-fg font-mono">
          Active Sessions ({{ sessions.length }})
        </h2>
      </div>
      <button
        v-if="otherSessionsCount > 0"
        type="button"
        class="btn btn-sm text-err"
        @click="emit('revokeOthers')"
      >
        <LogOut class="h-3.5 w-3.5" />
        <span>Revoke Other Sessions ({{ otherSessionsCount }})</span>
      </button>
    </div>

    <div class="p-4">
      <div v-if="loading" class="text-xs text-muted">Loading sessions...</div>
      <div v-else-if="sessions.length === 0" class="text-xs text-muted">
        No active sessions found.
      </div>
      <div v-else class="divide-y divide-border border border-border rounded-ui">
        <div
          v-for="s in sessions"
          :key="String(s.id)"
          class="flex flex-wrap items-center justify-between gap-3 px-3.5 py-2.5"
        >
          <div class="min-w-0 flex-1 space-y-0.5">
            <div class="flex flex-wrap items-center gap-2">
              <span class="break-all text-xs font-medium text-fg">
                {{ s.user_agent || 'Unknown client' }}
              </span>
              <span v-if="s.auth_provider" class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-border bg-obi text-muted rounded-chip">
                {{ s.auth_provider }}
              </span>
              <span v-if="s.is_current" class="px-1.5 py-0.5 font-mono text-[10px] uppercase bg-ok-soft text-ok rounded-chip">
                Current
              </span>
            </div>
            <div class="font-mono text-[11px] text-muted tabular-nums">
              IP {{ s.ip_address || 'unknown' }} · Created {{ formatDate(s.created_at) }} · Expires
              {{ formatDate(s.expires_at) }}
            </div>
          </div>
          <button
            type="button"
            class="inline-flex h-10 sm:h-8 shrink-0 items-center gap-1 border border-border bg-bg px-2.5 text-xs text-err hover:border-err/50 rounded-ui cursor-pointer"
            @click="emit('revoke', s)"
          >
            <Trash2 class="h-3.5 w-3.5" />
            {{ s.is_current ? 'Sign Out' : 'Revoke' }}
          </button>
        </div>
      </div>
    </div>
  </section>
</template>
