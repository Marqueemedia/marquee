<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue';
import { useRouter } from 'vue-router';
import {
  Check,
  CheckCircle2,
  Copy,
  KeyRound,
  Link2,
  LogOut,
  Plus,
  RefreshCw,
  Search,
  Shield,
  Trash2,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import {
  createApiKey,
  deleteApiKey,
  listApiKeys,
  listAuditLogs,
  listSessions,
  revokeOtherSessions,
  revokeSession,
  type ApiKeyResponse,
  type AuditLogResponse,
  type SessionResponse,
} from '@/api/security';
import { getGeneralSettings } from '@/api/settings';
import { ApiClientError } from '@/lib/api';
import { formatAuditEvent, type FormattedAuditEvent } from '@/lib/auditFormat';
import { copyToClipboard } from '@/lib/clipboard';
import { formatDateTime, formatRelative } from '@/lib/format';
import { resolvePublicOrigin } from '@/lib/formUtils';
import { useAuthStore } from '@/stores/auth';

type AuditCategory =
  | ''
  | 'auth.'
  | 'api_key.'
  | 'iam.'
  | 'security.'
  | 'settings.'
  | 'integration.'
  | 'library.'
  | 'media.'
  | 'system.';

const ALL_SCOPES = [
  'library.view',
  'library.manage',
  'library.delete',
  'calendar.view',
  'queue.view',
  'queue.manage',
  'system.settings',
  'system.users',
  'system.audit',
];

const API_KEY_PRESETS = [
  {
    id: 'seerr',
    label: 'Seerr / Jellyseerr',
    defaultName: 'Seerr',
    scopes: ['library.view', 'library.manage', 'queue.view', 'queue.manage'],
    note: 'Add/monitor media requests, manage request tags, trigger searches, and track download queue progress. Add library.delete only if you want Seerr admins to delete media from Marquee.',
  },
  {
    id: 'bazarr',
    label: 'Bazarr',
    defaultName: 'Bazarr',
    scopes: ['library.view', 'library.manage', 'queue.view'],
    note: 'Sync movies, series, episodes, and media files, read import history, and trigger post-subtitle rescans.',
  },
  {
    id: 'recyclarr',
    label: 'Recyclarr / Profilarr',
    defaultName: 'Recyclarr',
    scopes: ['library.view', 'system.settings'],
    note: 'Sync custom formats, quality profiles, quality definitions, delay/release profiles, naming, and media management settings.',
  },
  {
    id: 'homepage',
    label: 'Homepage / Homarr',
    defaultName: 'Homepage Widget',
    scopes: ['library.view', 'queue.view', 'calendar.view'],
    note: 'Read-only library counts, wanted/missing totals, download queue, and upcoming calendar widgets.',
  },
  {
    id: 'maintainerr',
    label: 'Maintainerr',
    defaultName: 'Maintainerr',
    scopes: ['library.view', 'library.manage', 'library.delete', 'queue.view'],
    note: 'Audit library/history, unmonitor items, manage tags & import exclusions, and delete expired media files.',
  },
  {
    id: 'huntarr',
    label: 'Huntarr / Cleanuparr',
    defaultName: 'Huntarr',
    scopes: ['library.view', 'queue.view', 'queue.manage'],
    note: 'Read wanted/missing/cutoff items, inspect queue & blocklist, trigger searches, and clear stalled downloads.',
  },
  {
    id: 'companion',
    label: 'nzb360 / LunaSea',
    defaultName: 'Mobile Companion',
    scopes: [
      'library.view',
      'library.manage',
      'library.delete',
      'calendar.view',
      'queue.view',
      'queue.manage',
    ],
    note: 'Full library, calendar, search, and queue control without system settings, user management, or audit log access.',
  },
];

const AUDIT_CATEGORIES: { id: AuditCategory; label: string }[] = [
  { id: '', label: 'All' },
  { id: 'auth.', label: 'Auth' },
  { id: 'api_key.', label: 'API Keys' },
  { id: 'iam.', label: 'IAM' },
  { id: 'security.', label: 'Security' },
  { id: 'settings.', label: 'Settings' },
  { id: 'integration.', label: 'Integrations' },
  { id: 'library.', label: 'Libraries' },
  { id: 'media.', label: 'Media' },
  { id: 'system.', label: 'System' },
];

const auth = useAuthStore();
const router = useRouter();
const activeTab = ref<'keys' | 'sessions' | 'audit'>('keys');
const loading = ref(true);
const error = ref('');
const feedback = ref('');

const apiKeys = ref<ApiKeyResponse[]>([]);
const sessions = ref<SessionResponse[]>([]);
const auditLogs = ref<AuditLogResponse[]>([]);

const newKeyName = ref('');
const keyScopeMode = ref<'full' | 'restricted'>('full');
const selectedScopes = ref<string[]>([]);
const activePresetId = ref<string | null>(null);
const creatingKey = ref(false);
const revealedKey = ref<string | null>(null);
const copiedKey = ref(false);
const copiedEndpointId = ref<string | null>(null);
const configuredPublicUrl = ref('');
const endpointOriginMode = ref<'public' | 'local'>('public');

const auditCategory = ref<AuditCategory>('');
const auditSearch = ref('');
const auditPage = ref(1);
const auditPageSize = ref<25 | 50>(25);
const auditTotal = ref(0);
const auditHasMore = ref(false);
const expandedAuditIds = ref<Set<string>>(new Set());
let loadSeq = 0;

function toggleAuditRaw(id: string): void {
  const next = new Set(expandedAuditIds.value);
  if (next.has(id)) next.delete(id);
  else next.add(id);
  expandedAuditIds.value = next;
}

const deleteTarget = ref<{
  kind: 'key' | 'session' | 'other_sessions';
  id: string;
  label: string;
  isCurrent?: boolean;
} | null>(null);
const deleting = ref(false);
const deleteError = ref<string | null>(null);

function requestDelete(target: {
  kind: 'key' | 'session' | 'other_sessions';
  id: string;
  label: string;
  isCurrent?: boolean;
}): void {
  deleteError.value = null;
  deleteTarget.value = target;
}

function closeDeleteModal(): void {
  deleteTarget.value = null;
  deleteError.value = null;
}

const canViewAudit = computed(() => auth.hasPermission('system.audit'));
const canViewSettings = computed(() => auth.hasPermission('system.settings'));

const publicOrigin = computed(() => resolvePublicOrigin(configuredPublicUrl.value) || 'http://localhost:9898');
const localOrigin = computed(() => resolvePublicOrigin('') || 'http://localhost:9898');
const hasDistinctOrigins = computed(
  () =>
    Boolean(configuredPublicUrl.value.trim()) &&
    publicOrigin.value.toLowerCase() !== localOrigin.value.toLowerCase(),
);
const activeOrigin = computed(() =>
  hasDistinctOrigins.value && endpointOriginMode.value === 'local'
    ? localOrigin.value
    : publicOrigin.value,
);

const connectionEndpoints = computed(() => [
  {
    id: 'radarr',
    label: 'Radarr v3 Shim (Movies)',
    url: `${activeOrigin.value}/radarr`,
    hint: `Seerr Base URL: /radarr (do not include /api/v3) · API root: ${activeOrigin.value}/radarr/api/v3`,
  },
  {
    id: 'sonarr',
    label: 'Sonarr v3 Shim (Series & Anime)',
    url: `${activeOrigin.value}/sonarr`,
    hint: `Seerr Base URL: /sonarr (do not include /api/v3) · API root: ${activeOrigin.value}/sonarr/api/v3`,
  },
  {
    id: 'unified_arr',
    label: 'Unified *arr v3 Shim (All Media)',
    url: activeOrigin.value,
    hint: `API root: ${activeOrigin.value}/api/v3 · All movie, series & anime libraries`,
  },
  {
    id: 'native_v1',
    label: 'Native Marquee API v1',
    url: `${activeOrigin.value}/api/v1`,
    hint: `OpenAPI spec: ${activeOrigin.value}/api/v1/openapi.json · Use X-Api-Key or Authorization: Bearer`,
  },
]);

async function copyEndpointUrl(id: string, value: string): Promise<void> {
  const ok = await copyToClipboard(value);
  if (ok) {
    copiedEndpointId.value = id;
    setTimeout(() => {
      if (copiedEndpointId.value === id) copiedEndpointId.value = null;
    }, 2000);
  } else {
    error.value = 'Unable to copy automatically — please select and copy the URL manually.';
  }
}

const availableScopes = computed(() => {
  const userPerms = auth.principal?.permissions ?? [];
  if (userPerms.length > 0) return [...userPerms].sort();
  return ALL_SCOPES;
});

const otherSessionsCount = computed(() => sessions.value.filter((s) => !s.is_current).length);

const formattedAuditLogs = computed<Array<{ ev: AuditLogResponse; fmt: FormattedAuditEvent }>>(() =>
  auditLogs.value.map((ev) => ({ ev, fmt: formatAuditEvent(ev) })),
);

const filteredAuditLogs = computed(() => {
  const q = auditSearch.value.trim().toLowerCase();
  if (!q) return formattedAuditLogs.value;
  return formattedAuditLogs.value.filter(({ ev, fmt }) => {
    const hay = [
      fmt.label,
      fmt.summary,
      ev.event_type,
      ev.user_id ?? '',
      ev.provider ?? '',
      ev.ip_address ?? '',
      ev.details ? JSON.stringify(ev.details) : '',
    ]
      .join(' ')
      .toLowerCase();
    return hay.includes(q);
  });
});

const auditTotalPages = computed(() =>
  Math.max(1, Math.ceil((auditTotal.value || auditLogs.value.length) / auditPageSize.value)),
);

const tabs = computed(() => [
  { id: 'keys', label: 'API Keys', count: apiKeys.value.length },
  { id: 'sessions', label: 'Active Sessions', count: sessions.value.length },
  ...(canViewAudit.value
    ? [{ id: 'audit', label: 'Audit Log', count: auditTotal.value || auditLogs.value.length }]
    : []),
]);

const activePreset = computed(
  () => API_KEY_PRESETS.find((p) => p.id === activePresetId.value) ?? null,
);

function toggleScope(scope: string): void {
  activePresetId.value = null;
  const idx = selectedScopes.value.indexOf(scope);
  if (idx >= 0) selectedScopes.value.splice(idx, 1);
  else selectedScopes.value.push(scope);
}

function applyPreset(presetId: string): void {
  const preset = API_KEY_PRESETS.find((p) => p.id === presetId);
  if (!preset) return;
  const trimmed = newKeyName.value.trim();
  const isPreviousPresetDefault = API_KEY_PRESETS.some((p) => p.defaultName === trimmed);
  keyScopeMode.value = 'restricted';
  selectedScopes.value = preset.scopes.filter((s) => availableScopes.value.includes(s));
  activePresetId.value = preset.id;
  if (!trimmed || isPreviousPresetDefault) {
    newKeyName.value = preset.defaultName;
  }
}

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

async function loadTab(): Promise<void> {
  if (activeTab.value === 'audit' && !canViewAudit.value) {
    activeTab.value = 'keys';
    return;
  }
  const seq = ++loadSeq;
  const tab = activeTab.value;
  loading.value = true;
  error.value = '';
  try {
    if (tab === 'keys') {
      const list = await listApiKeys();
      if (seq !== loadSeq) return;
      apiKeys.value = list;
    } else if (tab === 'sessions') {
      const list = await listSessions();
      if (seq !== loadSeq) return;
      sessions.value = list;
    } else {
      const page = await listAuditLogs({
        page: auditPage.value,
        page_size: auditPageSize.value,
        event_type: auditCategory.value || undefined,
      });
      if (seq !== loadSeq) return;
      auditLogs.value = page.items;
      auditTotal.value = page.total;
      auditHasMore.value = page.has_more;
    }
  } catch (err) {
    if (seq !== loadSeq) return;
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load security data.';
  } finally {
    if (seq === loadSeq) {
      loading.value = false;
    }
  }
}

async function handleCreateKey(): Promise<void> {
  if (!newKeyName.value.trim()) return;
  if (keyScopeMode.value === 'restricted' && selectedScopes.value.length === 0) {
    error.value = 'Select at least one permission scope for a restricted API key.';
    return;
  }
  creatingKey.value = true;
  error.value = '';
  feedback.value = '';
  try {
    const res = await createApiKey({
      name: newKeyName.value.trim(),
      scopes: keyScopeMode.value === 'restricted' ? [...selectedScopes.value] : null,
    });
    revealedKey.value = res.raw_key;
    newKeyName.value = '';
    keyScopeMode.value = 'full';
    selectedScopes.value = [];
    activePresetId.value = null;
    await loadTab();
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to create API key.';
  } finally {
    creatingKey.value = false;
  }
}

async function copyRevealed(): Promise<void> {
  if (!revealedKey.value) return;
  const ok = await copyToClipboard(revealedKey.value);
  if (ok) {
    copiedKey.value = true;
    setTimeout(() => (copiedKey.value = false), 2000);
  } else {
    error.value = 'Unable to copy automatically — please select and copy the key manually.';
  }
}

async function confirmDelete(): Promise<void> {
  if (!deleteTarget.value) return;
  deleting.value = true;
  deleteError.value = null;
  error.value = '';
  feedback.value = '';
  try {
    const target = deleteTarget.value;
    if (target.kind === 'key') {
      await deleteApiKey(target.id);
      feedback.value = `Revoked API key "${target.label}".`;
    } else if (target.kind === 'session') {
      await revokeSession(target.id);
      if (target.isCurrent) {
        closeDeleteModal();
        await auth.logout();
        if (router) await router.replace('/login');
        return;
      }
      feedback.value = 'Session revoked.';
    } else {
      const res = await revokeOtherSessions();
      feedback.value = `Revoked ${res.revoked} other session(s).`;
    }
    closeDeleteModal();
    await loadTab();
  } catch (err) {
    deleteError.value = err instanceof ApiClientError ? err.message : 'Revocation failed.';
  } finally {
    deleting.value = false;
  }
}

watch(activeTab, () => void loadTab());
watch([auditCategory, auditPageSize], () => {
  auditPage.value = 1;
  expandedAuditIds.value = new Set();
  if (activeTab.value === 'audit') void loadTab();
});
onMounted(() => {
  void loadTab();
  if (canViewSettings.value) {
    void getGeneralSettings()
      .then((gen) => {
        configuredPublicUrl.value = gen.public_url ?? '';
      })
      .catch(() => {
        // Non-fatal: fall back to current browser origin
      });
  }
});
</script>

<template>
  <div class="space-y-4 max-w-5xl min-w-0">
    <p class="text-sm text-muted">
      Manage your account's scoped API keys and active sessions, and inspect the instance-wide security audit log.
    </p>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="Security sections" />

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <!-- Tab 1: API Keys -->
    <section v-if="activeTab === 'keys'" class="space-y-4">
      <div
        v-if="revealedKey"
        class="border border-ok/40 bg-ok-soft text-ok p-4 rounded-ui space-y-2"
      >
        <div class="text-xs font-semibold">API Key Created — Copy now (shown once only)</div>
        <div class="flex flex-col sm:flex-row sm:items-center gap-2">
          <code class="font-mono text-xs bg-bg text-fg px-2.5 py-1.5 border border-border rounded-ui break-all flex-1">
            {{ revealedKey }}
          </code>
          <button type="button" class="btn btn-sm shrink-0" @click="copyRevealed">
            <Check v-if="copiedKey" class="h-3.5 w-3.5 text-ok" />
            <Copy v-else class="h-3.5 w-3.5" />
            <span>{{ copiedKey ? 'Copied' : 'Copy' }}</span>
          </button>
        </div>
      </div>

      <form class="border border-border bg-card rounded-ui p-4 space-y-3" @submit.prevent="handleCreateKey">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <span class="micro-label">NEW API KEY</span>
          <div class="flex flex-wrap items-center gap-1.5">
            <span class="font-mono text-[10px] text-muted uppercase">Presets:</span>
            <button
              v-for="preset in API_KEY_PRESETS"
              :key="preset.id"
              type="button"
              class="px-2 py-0.5 text-[11px] font-mono border rounded-chip cursor-pointer transition-colors"
              :class="
                activePresetId === preset.id && keyScopeMode === 'restricted'
                  ? 'border-accent bg-obi text-fg font-semibold'
                  : 'border-border bg-bg hover:border-accent text-muted hover:text-fg'
              "
              @click="applyPreset(preset.id)"
            >
              {{ preset.label }}
            </button>
          </div>
        </div>

        <div class="flex flex-col sm:flex-row gap-2">
          <input
            v-model="newKeyName"
            type="text"
            class="field text-base sm:text-sm flex-1"
            placeholder="Key name (e.g. Jellyseerr, Homepage)"
            required
          />
          <button type="submit" class="btn btn-primary shrink-0" :disabled="creatingKey">
            <Plus class="h-3.5 w-3.5" />
            <span>Generate API Key</span>
          </button>
        </div>

        <div class="flex flex-wrap items-center gap-4 text-xs">
          <label class="inline-flex items-center gap-1.5 cursor-pointer">
            <input v-model="keyScopeMode" type="radio" value="full" class="accent-[var(--accent)]" />
            <span>Full Account Access</span>
          </label>
          <label class="inline-flex items-center gap-1.5 cursor-pointer">
            <input v-model="keyScopeMode" type="radio" value="restricted" class="accent-[var(--accent)]" />
            <span>Restricted Scopes (Recommended)</span>
          </label>
        </div>

        <div v-if="keyScopeMode === 'restricted'" class="border border-border bg-bg rounded-ui p-3 space-y-2">
          <div class="micro-label text-[10px]">ALLOWED PERMISSIONS</div>
          <p v-if="activePreset" class="text-xs text-muted">
            <strong class="text-fg">{{ activePreset.label }}:</strong> {{ activePreset.note }}
          </p>
          <div class="grid grid-cols-2 sm:grid-cols-3 gap-2">
            <label
              v-for="scope in availableScopes"
              :key="scope"
              class="inline-flex items-center gap-2 text-xs font-mono text-fg cursor-pointer"
            >
              <input
                type="checkbox"
                class="accent-[var(--accent)]"
                :checked="selectedScopes.includes(scope)"
                @change="toggleScope(scope)"
              />
              <span>{{ scope }}</span>
            </label>
          </div>
        </div>
      </form>

      <div class="divide-y divide-border border border-border rounded-ui bg-card">
        <div v-if="!loading && apiKeys.length === 0" class="py-10 text-center text-xs font-mono text-muted">
          No API keys created yet.
        </div>
        <div
          v-for="k in apiKeys"
          :key="String(k.id)"
          class="p-3.5 flex items-center justify-between gap-2 min-w-0"
        >
          <div class="min-w-0 space-y-1">
            <div class="flex flex-wrap items-center gap-2">
              <KeyRound class="h-3.5 w-3.5 text-accent shrink-0" />
              <span class="text-sm font-semibold text-fg truncate">{{ k.name }}</span>
              <span class="font-mono text-xs text-muted">{{ k.key_prefix }}…</span>
              <span
                v-if="!k.scopes || k.scopes.length === 0"
                class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi text-muted rounded-chip"
              >
                Full Access
              </span>
              <span
                v-for="sc in k.scopes ?? []"
                :key="sc"
                class="px-1.5 py-0.5 font-mono text-[10px] border border-accent/40 bg-bg text-fg rounded-chip"
              >
                {{ sc }}
              </span>
            </div>
            <div class="font-mono text-[11px] text-muted">
              Created {{ formatDateTime(k.created_at) }}
              <template v-if="k.last_used_at"> · Last used {{ formatRelative(k.last_used_at) }}</template>
            </div>
          </div>
          <button
            type="button"
            class="btn btn-sm text-err shrink-0"
            :aria-label="`Revoke API key ${k.name}`"
            title="Revoke API key"
            @click="requestDelete({ kind: 'key', id: String(k.id), label: k.name })"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      <!-- API & *arr Connection URLs -->
      <section class="border border-border bg-card rounded-ui overflow-hidden">
        <header class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
          <div class="flex items-center gap-2">
            <Link2 class="h-3.5 w-3.5 text-accent shrink-0" />
            <span class="micro-label">CONNECTION URLS</span>
          </div>
          <div class="flex flex-wrap items-center gap-2">
            <div
              v-if="hasDistinctOrigins"
              class="inline-flex border border-border rounded-ui overflow-hidden bg-bg"
              role="group"
              aria-label="Connection URL base origin"
            >
              <button
                type="button"
                class="px-2.5 py-1 text-[11px] font-mono cursor-pointer transition-colors"
                :class="endpointOriginMode === 'public' ? 'bg-obi text-fg font-semibold' : 'text-muted hover:text-fg'"
                @click="endpointOriginMode = 'public'"
              >
                Public URL
              </button>
              <button
                type="button"
                class="px-2.5 py-1 text-[11px] font-mono cursor-pointer transition-colors"
                :class="endpointOriginMode === 'local' ? 'bg-obi text-fg font-semibold' : 'text-muted hover:text-fg'"
                @click="endpointOriginMode = 'local'"
              >
                Local / LAN
              </button>
            </div>
            <button
              v-if="canViewSettings"
              type="button"
              class="btn btn-sm"
              @click="router?.push('/settings/integrations')"
            >
              <span>Per-Library Shims &amp; Templates</span>
            </button>
          </div>
        </header>

        <div class="divide-y divide-border">
          <div v-for="ep in connectionEndpoints" :key="ep.id" class="p-3.5 space-y-1.5 min-w-0">
            <div class="text-xs font-semibold text-fg">{{ ep.label }}</div>
            <div class="flex items-center gap-2 min-w-0">
              <code class="flex-1 min-w-0 font-mono text-xs bg-bg border border-border rounded-ui px-2.5 py-1.5 text-fg break-all">
                {{ ep.url }}
              </code>
              <button
                type="button"
                class="btn btn-sm shrink-0"
                @click="copyEndpointUrl(ep.id, ep.url)"
              >
                <Check v-if="copiedEndpointId === ep.id" class="h-3.5 w-3.5 text-ok" />
                <Copy v-else class="h-3.5 w-3.5" />
                <span>{{ copiedEndpointId === ep.id ? 'Copied' : 'Copy' }}</span>
              </button>
            </div>
            <p class="font-mono text-[11px] text-muted break-all">{{ ep.hint }}</p>
          </div>
        </div>
      </section>
    </section>

    <!-- Tab 2: Active Sessions -->
    <section v-else-if="activeTab === 'sessions'" class="space-y-3">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <p class="text-xs text-muted">
          Showing active browser sessions for your signed-in account.
        </p>
        <button
          v-if="otherSessionsCount > 0"
          type="button"
          class="btn btn-sm text-err"
          @click="requestDelete({ kind: 'other_sessions', id: 'others', label: `${otherSessionsCount} other session(s)` })"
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
            @click="requestDelete({ kind: 'session', id: s.id, label: s.ip_address || s.id, isCurrent: s.is_current })"
          >
            Revoke
          </button>
        </div>
      </div>
    </section>

    <!-- Tab 3: Audit Log -->
    <section v-else class="space-y-3">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex flex-wrap gap-1.5">
          <button
            v-for="cat in AUDIT_CATEGORIES"
            :key="cat.id"
            type="button"
            class="px-2.5 py-1 text-xs font-mono border rounded-chip cursor-pointer"
            :class="auditCategory === cat.id ? 'border-accent bg-accent text-accent-fg' : 'border-border bg-card text-muted'"
            @click="auditCategory = cat.id"
          >
            {{ cat.label }}
          </button>
        </div>
        <div class="flex items-center gap-2">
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
          <button type="button" class="btn btn-sm" aria-label="Refresh audit log" @click="loadTab">
            <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': loading }" />
          </button>
        </div>
      </div>

      <div class="divide-y divide-border border border-border rounded-ui bg-card">
        <div v-if="!loading && filteredAuditLogs.length === 0" class="py-10 text-center text-xs font-mono text-muted">
          No audit events match the current filter.
        </div>
        <div
          v-for="{ ev, fmt } in filteredAuditLogs"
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
        v-if="auditTotal > 0 || auditPage > 1 || auditHasMore"
        class="flex flex-wrap items-center justify-between gap-2 pt-1 font-mono text-xs text-muted"
      >
        <span>
          Page {{ auditPage }} of {{ auditTotalPages }} · {{ auditTotal }} event{{ auditTotal === 1 ? '' : 's' }}
        </span>
        <div class="flex flex-wrap items-center gap-2">
          <label class="inline-flex items-center gap-1.5 text-[11px]">
            <span>Per page</span>
            <select
              v-model.number="auditPageSize"
              aria-label="Audit entries per page"
              class="field h-7 py-0 px-2 text-base sm:text-xs font-mono"
            >
              <option :value="25">25</option>
              <option :value="50">50</option>
            </select>
          </label>
          <div class="flex items-center gap-1.5">
            <button
              type="button"
              class="btn btn-sm"
              :disabled="loading || auditPage <= 1"
              @click="
                auditPage -= 1;
                void loadTab();
              "
            >
              Previous
            </button>
            <button
              type="button"
              class="btn btn-sm"
              :disabled="loading || !auditHasMore"
              @click="
                auditPage += 1;
                void loadTab();
              "
            >
              Next
            </button>
          </div>
        </div>
      </div>
    </section>

    <ConfirmModal
      :open="Boolean(deleteTarget)"
      :title="
        deleteTarget?.kind === 'key'
          ? 'Revoke API Key'
          : deleteTarget?.kind === 'other_sessions'
            ? 'Revoke All Other Sessions'
            : 'Revoke Session'
      "
      :message="
        deleteTarget
          ? deleteTarget.isCurrent
            ? `Revoke your current session (${deleteTarget.label})? You will be signed out immediately.`
            : `Revoke '${deleteTarget.label}'?`
          : null
      "
      confirm-label="Revoke"
      danger
      :busy="deleting"
      :error="deleteError"
      @close="closeDeleteModal"
      @confirm="confirmDelete"
    />
  </div>
</template>
