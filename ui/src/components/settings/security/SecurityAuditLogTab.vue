<script setup lang="ts">
/**
 * Paginated security audit log tab panel for `/settings/system?tab=audit`.
 * Provides category chips, user filter, client-side search, raw JSON disclosure, and pagination.
 */
import { computed, ref, watch } from 'vue';
import { RefreshCw, Search } from 'lucide-vue-next';
import type { UserResponse } from '@/api/iam';
import type { AuditLogResponse } from '@/api/security';
import type { AuditCategory } from '@/composables/useAuditLogTab';
import { formatAuditEvent, type FormattedAuditEvent } from '@/lib/auditFormat';
import { formatDateTime } from '@/lib/format';

const AUDIT_CATEGORIES: { id: AuditCategory; label: string }[] = [
  { id: '', label: 'All' },
  { id: 'auth.', label: 'Auth' },
  { id: 'account.', label: 'Account' },
  { id: 'api_key.', label: 'API Keys' },
  { id: 'iam.', label: 'IAM' },
  { id: 'invites.', label: 'Invites' },
  { id: 'requests.', label: 'Requests' },
  { id: 'import_list.', label: 'Import Lists' },
  { id: 'security.', label: 'Security' },
  { id: 'settings.', label: 'Settings' },
  { id: 'integration.', label: 'Integrations' },
  { id: 'library.', label: 'Libraries' },
  { id: 'media.', label: 'Media' },
  { id: 'system.', label: 'System' },
];

const props = defineProps<{
  logs: AuditLogResponse[];
  knownUsers: UserResponse[];
  canManageUsers: boolean;
  loading: boolean;
  total: number;
  hasMore: boolean;
  page: number;
  pageSize: 25 | 50;
  category: AuditCategory;
  userId: string;
}>();

const emit = defineEmits<{
  'update:category': [value: AuditCategory];
  'update:userId': [value: string];
  'update:page': [value: number];
  'update:pageSize': [value: 25 | 50];
  refresh: [];
}>();

const auditSearch = ref('');
const expandedAuditIds = ref<Set<string>>(new Set());

watch(
  () => [props.category, props.userId, props.pageSize],
  () => {
    expandedAuditIds.value = new Set();
  },
);

const userNameById = computed(() => {
  const map = new Map<string, string>();
  for (const u of props.knownUsers) {
    map.set(String(u.id), u.username);
  }
  return map;
});

function formatAuditActor(userId: string | null | undefined): string | null {
  if (!userId) return null;
  return userNameById.value.get(userId) ?? `${userId.slice(0, 8)}…`;
}

function toggleAuditRaw(id: string): void {
  const next = new Set(expandedAuditIds.value);
  if (next.has(id)) next.delete(id);
  else next.add(id);
  expandedAuditIds.value = next;
}

const formattedLogs = computed<Array<{ ev: AuditLogResponse; fmt: FormattedAuditEvent }>>(() =>
  props.logs.map((ev) => ({ ev, fmt: formatAuditEvent(ev) })),
);

const filteredLogs = computed(() => {
  const q = auditSearch.value.trim().toLowerCase();
  if (!q) return formattedLogs.value;
  return formattedLogs.value.filter(({ ev, fmt }) => {
    const actorName = ev.user_id ? userNameById.value.get(ev.user_id) ?? '' : '';
    const hay = [
      fmt.label,
      fmt.summary,
      ev.event_type,
      ev.user_id ?? '',
      actorName,
      ev.provider ?? '',
      ev.ip_address ?? '',
      ev.details ? JSON.stringify(ev.details) : '',
    ]
      .join(' ')
      .toLowerCase();
    return hay.includes(q);
  });
});

const totalPages = computed(() =>
  Math.max(1, Math.ceil((props.total || props.logs.length) / props.pageSize)),
);

function auditBadgeClass(eventType: string): string {
  if (
    eventType.includes('failed') ||
    eventType.includes('deleted') ||
    eventType.includes('revoked') ||
    eventType.includes('denied') ||
    eventType.includes('rejected') ||
    eventType.includes('rate_limited')
  ) {
    return 'border-err/40 bg-err-soft text-err';
  }
  if (eventType.includes('success') || eventType.includes('created')) {
    return 'border-ok/40 bg-ok-soft text-ok';
  }
  return 'border-border bg-obi text-fg';
}
</script>

<template>
  <section class="space-y-3">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="flex flex-wrap gap-1.5">
        <button
          v-for="cat in AUDIT_CATEGORIES"
          :key="cat.id"
          type="button"
          class="px-2.5 py-1 text-xs font-mono border rounded-chip cursor-pointer"
          :class="category === cat.id ? 'border-accent bg-accent text-accent-fg' : 'border-border bg-card text-muted'"
          @click="emit('update:category', cat.id)"
        >
          {{ cat.label }}
        </button>
      </div>
      <div class="flex flex-wrap items-center gap-2">
        <select
          v-if="canManageUsers && knownUsers.length > 0"
          :value="userId"
          aria-label="Filter audit events by user"
          class="field w-auto max-w-full text-base sm:text-xs font-mono"
          @change="emit('update:userId', ($event.target as HTMLSelectElement).value)"
        >
          <option value="">All users</option>
          <option v-for="u in knownUsers" :key="u.id" :value="String(u.id)">
            {{ u.username }}
          </option>
        </select>
        <div class="relative">
          <Search class="h-3.5 w-3.5 text-muted absolute left-2.5 top-1/2 -translate-y-1/2" />
          <input
            v-model="auditSearch"
            type="search"
            aria-label="Filter audit events"
            class="field pl-8 text-base sm:text-sm w-48 sm:w-56"
            placeholder="Filter events…"
          />
        </div>
        <button type="button" class="btn btn-sm" aria-label="Refresh audit log" @click="emit('refresh')">
          <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': loading }" />
        </button>
      </div>
    </div>

    <div class="divide-y divide-border border border-border rounded-ui bg-card">
      <div v-if="!loading && filteredLogs.length === 0" class="py-10 text-center text-xs font-mono text-muted">
        No audit events match the current filter.
      </div>
      <div
        v-for="{ ev, fmt } in filteredLogs"
        :key="String(ev.id)"
        class="p-3 flex flex-col sm:flex-row sm:items-start justify-between gap-2 text-xs min-w-0"
      >
        <div class="min-w-0 flex-1 space-y-1">
          <div class="flex flex-wrap items-center gap-2">
            <span
              class="px-2 py-0.5 text-[11px] font-medium border rounded-chip"
              :class="auditBadgeClass(ev.event_type)"
              :title="fmt.rawType"
            >
              {{ fmt.label }}
            </span>
            <span
              v-if="formatAuditActor(ev.user_id)"
              class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-bg text-fg rounded-chip"
              :title="ev.user_id ?? undefined"
            >
              {{ formatAuditActor(ev.user_id) }}
            </span>
            <span v-if="ev.provider" class="font-mono text-[11px] text-muted">{{ ev.provider }}</span>
            <span v-if="ev.ip_address" class="font-mono text-[11px] text-subtle">{{ ev.ip_address }}</span>
          </div>
          <p v-if="fmt.summary" class="text-xs text-fg break-words">
            {{ fmt.summary }}
          </p>
          <div v-if="fmt.rawDetails" class="pt-0.5">
            <button
              type="button"
              class="font-mono text-[10px] text-muted hover:text-fg underline-offset-2 hover:underline cursor-pointer"
              :aria-expanded="expandedAuditIds.has(String(ev.id))"
              @click="toggleAuditRaw(String(ev.id))"
            >
              {{ expandedAuditIds.has(String(ev.id)) ? 'Hide details' : 'Show raw details' }}
            </button>
            <pre
              v-if="expandedAuditIds.has(String(ev.id))"
              class="mt-1.5 p-2 rounded-ui border border-border bg-bg font-mono text-[11px] text-muted overflow-x-auto whitespace-pre-wrap break-all"
            >{{ fmt.rawType }}
{{ fmt.rawDetails }}</pre>
          </div>
        </div>
        <span class="font-mono text-[11px] tabular-nums text-muted shrink-0">
          {{ formatDateTime(ev.created_at) }}
        </span>
      </div>
    </div>

    <div
      v-if="total > 0 || page > 1 || hasMore"
      class="flex flex-wrap items-center justify-between gap-2 pt-1 font-mono text-xs text-muted"
    >
      <span>
        Page {{ page }} of {{ totalPages }} · {{ total }} event{{ total === 1 ? '' : 's' }}
      </span>
      <div class="flex flex-wrap items-center gap-2">
        <label class="inline-flex items-center gap-1.5 text-[11px]">
          <span>Per page</span>
          <select
            :value="pageSize"
            aria-label="Audit entries per page"
            class="field h-7 py-0 px-2 text-base sm:text-xs font-mono"
            @change="emit('update:pageSize', Number(($event.target as HTMLSelectElement).value) as 25 | 50)"
          >
            <option :value="25">25</option>
            <option :value="50">50</option>
          </select>
        </label>
        <div class="flex items-center gap-1.5">
          <button
            type="button"
            class="btn btn-sm"
            :disabled="loading || page <= 1"
            @click="emit('update:page', page - 1); emit('refresh')"
          >
            Previous
          </button>
          <button
            type="button"
            class="btn btn-sm"
            :disabled="loading || !hasMore"
            @click="emit('update:page', page + 1); emit('refresh')"
          >
            Next
          </button>
        </div>
      </div>
    </div>
  </section>
</template>
