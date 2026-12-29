<script setup lang="ts">
import { Trash2, UserCheck } from 'lucide-vue-next';
import type {
  ExternalLinkedUserResponse,
  ExternalServerUserResponse,
  MarqueeUserOptionResponse,
} from '@/api/settings';

defineProps<{
  provider: 'plex' | 'jellyfin';
  serverUsers: ExternalServerUserResponse[];
  linkedUsers: ExternalLinkedUserResponse[];
  marqueeUsers: MarqueeUserOptionResponse[];
  grantSelection: Record<string, string>;
  roleOptions: string[];
  busyId: string | null;
  grantedHeading: string;
  emptyGrantedText: string;
  linkedPrefix: string;
}>();

const emit = defineEmits<{
  grant: [user: ExternalServerUserResponse];
  revoke: [externalId: string, label: string];
}>();
</script>

<template>
  <div v-if="serverUsers.length" class="divide-y divide-border rounded-ui border border-border bg-bg">
    <div
      v-for="u in serverUsers"
      :key="u.external_id"
      class="flex flex-wrap items-center justify-between gap-2 px-3 py-2.5 text-xs"
    >
      <div class="min-w-0 space-y-0.5">
        <div class="flex flex-wrap items-center gap-1.5">
          <span class="font-semibold text-fg">{{ u.username }}</span>
          <span v-if="provider === 'plex' && u.is_owner" class="chip text-info">OWNER</span>
          <span v-if="provider === 'jellyfin' && u.is_admin" class="chip text-info">SERVER ADMIN</span>
          <span v-if="provider === 'jellyfin' && u.disabled" class="chip text-warn">DISABLED</span>
          <span v-if="u.linked_user_id" class="chip text-ok">ACCESS GRANTED</span>
        </div>
        <div
          v-if="(provider === 'plex' && (u.email || u.linked_username)) || (provider === 'jellyfin' && u.linked_username)"
          class="text-[11px] text-muted"
        >
          <span v-if="provider === 'plex' && u.email">{{ u.email }}</span>
          <span v-if="u.linked_username">
            {{ provider === 'plex' && u.email ? ' · ' : '' }}Linked to {{ u.linked_username }} ({{ u.linked_roles.join(', ') }})
          </span>
        </div>
      </div>
      <div class="flex flex-wrap items-center gap-1.5 shrink-0">
        <button
          v-if="u.linked_user_id"
          type="button"
          class="btn btn-sm btn-danger"
          :disabled="busyId === u.external_id"
          @click="emit('revoke', u.external_id, u.username)"
        >
          <Trash2 class="h-3.5 w-3.5" />
          <span>Revoke</span>
        </button>
        <template v-else>
          <select v-model="grantSelection[u.external_id]" aria-label="Role to grant" class="field w-auto max-w-full min-w-0 text-base sm:text-xs">
            <optgroup label="Create New Marquee User">
              <option v-for="r in roleOptions" :key="r" :value="`create:${r}`">New user ({{ r }})</option>
            </optgroup>
            <optgroup v-if="marqueeUsers.length" label="Link to Existing User">
              <option v-for="mu in marqueeUsers" :key="mu.id" :value="`link:${mu.id}`">
                Link → {{ mu.username }}
              </option>
            </optgroup>
          </select>
          <button
            type="button"
            class="btn btn-sm btn-primary"
            :disabled="busyId === u.external_id"
            @click="emit('grant', u)"
          >
            <UserCheck class="h-3.5 w-3.5" />
            <span>Grant Access</span>
          </button>
        </template>
      </div>
    </div>
  </div>

  <div class="space-y-1.5 pt-1">
    <span class="micro-label block">{{ grantedHeading }} ({{ linkedUsers.length }})</span>
    <p v-if="!linkedUsers.length" class="text-xs text-muted">{{ emptyGrantedText }}</p>
    <div v-else class="divide-y divide-border rounded-ui border border-border bg-bg">
      <div
        v-for="lu in linkedUsers"
        :key="lu.external_id"
        class="flex flex-wrap items-center justify-between gap-2 px-3 py-2 text-xs"
      >
        <div class="min-w-0">
          <span class="font-semibold text-fg">{{ lu.username }}</span>
          <span class="ml-2 font-mono text-[11px] text-muted">
            {{ linkedPrefix }}: {{ lu.external_username || lu.external_email || lu.external_id }} · {{ lu.roles.join(', ') }}
          </span>
        </div>
        <button
          type="button"
          class="btn btn-sm btn-danger"
          :disabled="busyId === lu.external_id"
          @click="emit('revoke', lu.external_id, lu.username)"
        >
          <Trash2 class="h-3.5 w-3.5" />
          <span>Revoke</span>
        </button>
      </div>
    </div>
  </div>
</template>
