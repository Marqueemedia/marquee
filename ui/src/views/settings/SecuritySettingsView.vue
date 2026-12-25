<script setup lang="ts">
/**
 * Security & Audit settings view (`/settings/security`).
 * Owns scoped API key CRUD (defaulting to least-privilege restricted scopes + optional expiration),
 * active session inspection/revocation with provider provenance, and paginated audit log browsing
 * with category & actor filtering.
 */
import { computed, onMounted, reactive, ref, watch } from 'vue';
import { useRouter } from 'vue-router';
import {
  Check,
  CheckCircle2,
  Copy,
  KeyRound,
  Link2,
  LogOut,
  Pencil,
  Plus,
  RefreshCw,
  Search,
  Shield,
  Trash2,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import { listUsers, type UserResponse } from '@/api/iam';
import {
  createApiKey,
  deleteApiKey,
  listApiKeys,
  listAuditLogs,
  listSessions,
  revokeOtherSessions,
  revokeSession,
  updateApiKey,
  type ApiKeyResponse,
  type AuditLogResponse,
  type SessionResponse,
} from '@/api/security';
import { ApiClientError } from '@/lib/api';
import { formatAuditEvent, type FormattedAuditEvent } from '@/lib/auditFormat';
import { copyToClipboard } from '@/lib/clipboard';
import { formatDateTime, formatRelative } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';

type AuditCategory =
  | ''
  | 'auth.'
  | 'account.'
  | 'api_key.'
  | 'iam.'
  | 'invites.'
  | 'requests.'
  | 'import_list.'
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
  'requests.create',
  'requests.auto_approve',
  'requests.unlimited',
  'requests.manage',
  'lists.personal',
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

const auth = useAuthStore();
const router = useRouter();
const activeTab = ref<'keys' | 'sessions' | 'audit'>('keys');
const loading = ref(true);
const error = ref('');
const feedback = ref('');

const apiKeys = ref<ApiKeyResponse[]>([]);
const sessions = ref<SessionResponse[]>([]);
const auditLogs = ref<AuditLogResponse[]>([]);
const knownUsers = ref<UserResponse[]>([]);

const newKeyName = ref('');
const keyScopeMode = ref<'full' | 'restricted'>('restricted');
const selectedScopes = ref<string[]>([]);
const keyExpiresPreset = ref<'never' | '30d' | '90d' | '365d'>('never');
const activePresetId = ref<string | null>(null);
const creatingKey = ref(false);
const revealedKey = ref<string | null>(null);
const copiedKey = ref(false);

// Edit API Key modal
const editingKey = ref<ApiKeyResponse | null>(null);
const savingEditKey = ref(false);
const editKeyError = ref('');
const editKeyForm = reactive({
  name: '',
  scopeMode: 'restricted' as 'full' | 'restricted',
  scopes: [] as string[],
  expiresAt: '',
  initialExpiresAt: '',
});

const auditCategory = ref<AuditCategory>('');
const auditUserId = ref('');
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
const canManageUsers = computed(() => auth.hasPermission('system.users'));

const userNameById = computed(() => {
  const map = new Map<string, string>();
  for (const u of knownUsers.value) {
    map.set(String(u.id), u.username);
  }
  return map;
});

function formatAuditActor(userId: string | null | undefined): string | null {
  if (!userId) return null;
  return userNameById.value.get(userId) ?? `${userId.slice(0, 8)}…`;
}

function isKeyExpired(iso: string | null | undefined): boolean {
  if (!iso) return false;
  return new Date(iso).getTime() <= Date.now();
}

function computeExpiryFromPreset(preset: 'never' | '30d' | '90d' | '365d'): string | null {
  if (preset === 'never') return null;
  const days = preset === '30d' ? 30 : preset === '90d' ? 90 : 365;
  return new Date(Date.now() + days * 24 * 60 * 60 * 1000).toISOString();
}

const availableScopes = computed(() => {
  if (auth.principal) return [...auth.principal.permissions].sort();
  return ALL_SCOPES;
});

const editVisibleScopes = computed(() => {
  const merged = new Set<string>(availableScopes.value);
  for (const s of editKeyForm.scopes) merged.add(s);
  return Array.from(merged).sort();
});

const otherSessionsCount = computed(() => sessions.value.filter((s) => !s.is_current).length);

const formattedAuditLogs = computed<Array<{ ev: AuditLogResponse; fmt: FormattedAuditEvent }>>(() =>
  auditLogs.value.map((ev) => ({ ev, fmt: formatAuditEvent(ev) })),
);

const filteredAuditLogs = computed(() => {
  const q = auditSearch.value.trim().toLowerCase();
  if (!q) return formattedAuditLogs.value;
  return formattedAuditLogs.value.filter(({ ev, fmt }) => {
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

function toggleEditScope(scope: string): void {
  const idx = editKeyForm.scopes.indexOf(scope);
  if (idx >= 0) editKeyForm.scopes.splice(idx, 1);
  else editKeyForm.scopes.push(scope);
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
      if (canManageUsers.value && knownUsers.value.length === 0) {
        knownUsers.value = await listUsers().catch(() => []);
      }
      const page = await listAuditLogs({
        page: auditPage.value,
        page_size: auditPageSize.value,
        event_type: auditCategory.value || undefined,
        user_id: auditUserId.value.trim() || undefined,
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
      expires_at: computeExpiryFromPreset(keyExpiresPreset.value),
    });
    revealedKey.value = res.raw_key;
    newKeyName.value = '';
    keyScopeMode.value = 'restricted';
    selectedScopes.value = [];
    keyExpiresPreset.value = 'never';
    activePresetId.value = null;
    await loadTab();
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to create API key.';
  } finally {
    creatingKey.value = false;
  }
}

function openEditKeyModal(k: ApiKeyResponse): void {
  if (isKeyExpired(k.expires_at)) return;
  editingKey.value = k;
  editKeyError.value = '';
  editKeyForm.name = k.name;
  editKeyForm.scopeMode = k.scopes && k.scopes.length > 0 ? 'restricted' : 'full';
  editKeyForm.scopes = [...(k.scopes ?? [])];
  const datePart = k.expires_at ? k.expires_at.slice(0, 10) : '';
  editKeyForm.expiresAt = datePart;
  editKeyForm.initialExpiresAt = datePart;
}

async function handleSaveEditKey(): Promise<void> {
  if (!editingKey.value) return;
  const name = editKeyForm.name.trim();
  if (!name) {
    editKeyError.value = 'API key name is required.';
    return;
  }
  if (editKeyForm.scopeMode === 'restricted' && editKeyForm.scopes.length === 0) {
    editKeyError.value = 'Select at least one permission scope for a restricted API key.';
    return;
  }
  savingEditKey.value = true;
  editKeyError.value = '';
  try {
    const expiresChanged = editKeyForm.expiresAt.trim() !== editKeyForm.initialExpiresAt.trim();
    const expiresIso = editKeyForm.expiresAt.trim()
      ? new Date(`${editKeyForm.expiresAt.trim()}T23:59:59Z`).toISOString()
      : null;
    const updated = await updateApiKey(String(editingKey.value.id), {
      name,
      scopes: editKeyForm.scopeMode === 'restricted' ? [...editKeyForm.scopes] : null,
      ...(expiresChanged ? { expires_at: expiresIso } : {}),
    });
    apiKeys.value = apiKeys.value.map((k) => (String(k.id) === String(updated.id) ? updated : k));
    feedback.value = `Updated API key "${updated.name}".`;
    editingKey.value = null;
  } catch (err) {
    editKeyError.value = err instanceof ApiClientError ? err.message : 'Failed to update API key.';
  } finally {
    savingEditKey.value = false;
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
        if (router) await router.replace({ path: '/login', query: { logged_out: '1' } });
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
watch([auditCategory, auditUserId, auditPageSize], () => {
  auditPage.value = 1;
  expandedAuditIds.value = new Set();
  if (activeTab.value === 'audit') void loadTab();
});
onMounted(() => {
  void loadTab();
});
</script>

<template>
  <div class="space-y-4 min-w-0">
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
          <select
            v-model="keyExpiresPreset"
            aria-label="API key expiration"
            class="field w-auto text-base sm:text-xs font-mono"
          >
            <option value="never">No expiry</option>
            <option value="30d">Expires in 30d</option>
            <option value="90d">Expires in 90d</option>
            <option value="365d">Expires in 1y</option>
          </select>
          <button type="submit" class="btn btn-primary shrink-0" :disabled="creatingKey">
            <Plus class="h-3.5 w-3.5" />
            <span>Generate API Key</span>
          </button>
        </div>

        <div class="flex flex-wrap items-center gap-4 text-xs">
          <label class="inline-flex items-center gap-1.5 cursor-pointer">
            <input v-model="keyScopeMode" type="radio" value="restricted" class="accent-[var(--accent)]" />
            <span>Restricted Scopes (Recommended)</span>
          </label>
          <label class="inline-flex items-center gap-1.5 cursor-pointer">
            <input v-model="keyScopeMode" type="radio" value="full" class="accent-[var(--accent)]" />
            <span>Full Account Access</span>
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
                v-if="isKeyExpired(k.expires_at)"
                class="px-1.5 py-0.5 font-mono text-[10px] uppercase bg-err-soft text-err rounded-chip"
              >
                Expired
              </span>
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
              <template v-if="k.expires_at"> · Expires {{ formatDateTime(k.expires_at) }}</template>
            </div>
          </div>
          <div class="flex items-center gap-1.5 shrink-0">
            <button
              v-if="!isKeyExpired(k.expires_at)"
              type="button"
              class="btn btn-sm"
              :aria-label="`Edit API key ${k.name}`"
              title="Edit API key"
              @click="openEditKeyModal(k)"
            >
              <Pencil class="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              class="btn btn-sm text-err"
              :aria-label="`Revoke API key ${k.name}`"
              title="Revoke API key"
              @click="requestDelete({ kind: 'key', id: String(k.id), label: k.name })"
            >
              <Trash2 class="h-3.5 w-3.5" />
            </button>
          </div>
        </div>
      </div>

      <!-- Single-home pointer to External Apps for Connection URLs -->
      <div
        v-if="canViewSettings"
        class="flex flex-wrap items-center justify-between gap-3 border border-border bg-card rounded-ui px-4 py-3 text-xs"
      >
        <div class="flex items-center gap-2 min-w-0 text-muted">
          <Link2 class="h-3.5 w-3.5 text-accent shrink-0" />
          <span>
            Need Radarr/Sonarr v3 shims, Native API v1, or Cross-Seed connection URLs?
          </span>
        </div>
        <button
          type="button"
          class="btn btn-sm shrink-0"
          @click="router?.push('/settings/integrations')"
        >
          <span>Open External Apps →</span>
        </button>
      </div>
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
        <div class="flex flex-wrap items-center gap-2">
          <select
            v-if="canManageUsers && knownUsers.length > 0"
            v-model="auditUserId"
            aria-label="Filter audit events by user"
            class="field w-auto max-w-full text-base sm:text-xs font-mono"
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

    <ArchitecturalModal
      :open="editingKey !== null"
      title="Edit API Key"
      size="md"
      :busy="savingEditKey"
      @close="editingKey = null"
    >
      <form id="security-edit-key-form" class="space-y-4" @submit.prevent="handleSaveEditKey">
        <p v-if="editKeyError" class="alert alert-err text-xs" role="alert">{{ editKeyError }}</p>
        <label class="block space-y-1">
          <span class="micro-label">Key Name</span>
          <input v-model="editKeyForm.name" type="text" class="field text-base sm:text-sm" maxlength="128" required />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Expiration Date (optional, UTC)</span>
          <input v-model="editKeyForm.expiresAt" type="date" class="field text-base sm:text-sm font-mono" />
        </label>
        <div class="flex flex-wrap items-center gap-4 text-xs">
          <label class="inline-flex items-center gap-1.5 cursor-pointer">
            <input v-model="editKeyForm.scopeMode" type="radio" value="restricted" class="accent-[var(--accent)]" />
            <span>Restricted Scopes</span>
          </label>
          <label class="inline-flex items-center gap-1.5 cursor-pointer">
            <input v-model="editKeyForm.scopeMode" type="radio" value="full" class="accent-[var(--accent)]" />
            <span>Full Account Access</span>
          </label>
        </div>
        <div
          v-if="editKeyForm.scopeMode === 'restricted'"
          class="border border-border bg-bg rounded-ui p-3 grid grid-cols-1 sm:grid-cols-2 gap-2"
        >
          <label
            v-for="scope in editVisibleScopes"
            :key="scope"
            class="inline-flex items-center gap-2 text-xs font-mono text-fg cursor-pointer"
          >
            <input
              type="checkbox"
              class="accent-[var(--accent)]"
              :checked="editKeyForm.scopes.includes(scope)"
              :disabled="!availableScopes.includes(scope) && !editKeyForm.scopes.includes(scope)"
              @change="toggleEditScope(scope)"
            />
            <span>
              {{ scope }}
              <span v-if="!availableScopes.includes(scope)" class="text-[10px] text-warn">(uncheck to remove)</span>
            </span>
          </label>
        </div>
      </form>
      <template #footer>
        <button type="button" class="btn" :disabled="savingEditKey" @click="editingKey = null">Cancel</button>
        <button type="submit" form="security-edit-key-form" class="btn btn-primary" :disabled="savingEditKey">
          Save Changes
        </button>
      </template>
    </ArchitecturalModal>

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
