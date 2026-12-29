<script setup lang="ts">
/**
 * Modal for discovering Jellyfin or Emby server users and bulk-importing or linking them
 * into Marquee with snapshotted roles, profile grants, and quotas.
 *
 * Requires interactive `system.settings` and `system.users` (enforced server-side by
 * `/settings/auth/jellyfin/users` and `/settings/auth/providers/{provider}/users/grant`).
 * Existing linked users are hidden; matching unlinked Marquee accounts auto-suggest `link`.
 */
import { computed, reactive, ref, watch } from 'vue';
import {
  AlertCircle,
  CheckCircle2,
  Loader2,
  RefreshCw,
  Server,
  Users,
} from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import ProfileGrantsPicker from '@/components/settings/requests/ProfileGrantsPicker.vue';
import QuotaLimitEditor from '@/components/settings/requests/QuotaLimitEditor.vue';
import { listMediaServers, type MediaServerResponse } from '@/api/integrations';
import type { QualityProfileResponse } from '@/api/quality';
import {
  putUserRequestPolicy,
  type RoleRequestPolicyResponse,
  type TvQuotaMode,
  type UserProfileGrantOverrideSpec,
} from '@/api/requests';
import {
  getAuthSettings,
  grantExternalAuthUser,
  listJellyfinAuthUsers,
  type ExternalServerUserResponse,
  type MarqueeUserOptionResponse,
} from '@/api/settings';
import { errorMessage } from '@/lib/api';

const props = withDefaults(
  defineProps<{
    open: boolean;
    profiles: QualityProfileResponse[];
    rolePolicies: RoleRequestPolicyResponse[];
    tvQuotaMode?: TvQuotaMode;
  }>(),
  {
    tvQuotaMode: 'series',
  },
);

const emit = defineEmits<{
  close: [];
  imported: [count: number];
}>();

const loading = ref(false);
const importing = ref(false);
const modalError = ref('');
const servers = ref<MediaServerResponse[]>([]);
const selectedServerId = ref('');
const serverUsers = ref<ExternalServerUserResponse[]>([]);
const marqueeUsers = ref<MarqueeUserOptionResponse[]>([]);
const rowAction = reactive<Record<string, string>>({});
const selectedExternalIds = ref<string[]>([]);

const draft = reactive({
  roleName: 'Requester',
  profileOverrides: [] as UserProfileGrantOverrideSpec[],
  movie_limit: '',
  movie_window_days: '',
  tv_limit: '',
  tv_window_days: '',
});

const selectedServer = computed(() =>
  servers.value.find((s) => String(s.id) === selectedServerId.value) ?? null,
);

const selectedProvider = computed<'jellyfin' | 'emby'>(() =>
  selectedServer.value?.server_type === 'emby' ? 'emby' : 'jellyfin',
);

const providerLabel = computed(() => {
  if (!selectedServer.value) return 'Jellyfin / Emby';
  return selectedServer.value.server_type === 'emby' ? 'Emby' : 'Jellyfin';
});

const availableToImport = computed(() =>
  serverUsers.value.filter((u) => !u.linked_user_id),
);

const alreadyLinkedCount = computed(() =>
  serverUsers.value.filter((u) => Boolean(u.linked_user_id)).length,
);

const selectedRolePolicy = computed(() =>
  props.rolePolicies.find((r) => r.role_name === draft.roleName) ?? null,
);

const roleOptions = computed(() => {
  const names = props.rolePolicies.map((r) => r.role_name);
  return names.length > 0 ? names : ['Requester'];
});

const submitActionLabel = computed(() => {
  const chosen = availableToImport.value.filter((u) =>
    selectedExternalIds.value.includes(u.external_id),
  );
  const linkCount = chosen.filter((u) =>
    (rowAction[u.external_id] ?? 'create').startsWith('link:'),
  ).length;
  const count = selectedExternalIds.value.length;
  if (count > 0 && linkCount === count) {
    return `Link Selected (${count})`;
  }
  if (linkCount > 0) {
    return `Import / Link Selected (${count})`;
  }
  return `Import Selected (${count})`;
});

function parseOptionalInt(raw: string | number | null | undefined): number | null {
  const trimmed = String(raw ?? '').trim();
  if (!trimmed) return null;
  const n = Number(trimmed);
  return Number.isFinite(n) ? Math.trunc(n) : null;
}

function normalizeBaseUrl(raw: string | null | undefined): string {
  return (raw ?? '').trim().replace(/\/+$/, '').toLowerCase();
}

function findMatchingMarqueeUser(
  u: ExternalServerUserResponse,
  candidates: MarqueeUserOptionResponse[],
  alreadyLinkedUserIds: Set<string>,
): MarqueeUserOptionResponse | null {
  const available = candidates.filter((mu) => !alreadyLinkedUserIds.has(mu.id));
  const email = (u.email ?? '').trim().toLowerCase();
  if (email) {
    const byEmail = available.find((mu) => (mu.email ?? '').trim().toLowerCase() === email);
    if (byEmail) return byEmail;
  }
  const uname = u.username.trim().toLowerCase();
  if (uname) {
    const byUsername = available.find((mu) => mu.username.trim().toLowerCase() === uname);
    if (byUsername) return byUsername;
  }
  return null;
}

async function initModal(): Promise<void> {
  modalError.value = '';
  selectedExternalIds.value = [];
  serverUsers.value = [];
  marqueeUsers.value = [];
  for (const key of Object.keys(rowAction)) {
    delete rowAction[key];
  }
  draft.roleName = roleOptions.value.includes('Requester')
    ? 'Requester'
    : (roleOptions.value[0] ?? 'Requester');
  draft.profileOverrides = [];
  draft.movie_limit = '';
  draft.movie_window_days = '';
  draft.tv_limit = '';
  draft.tv_window_days = '';

  loading.value = true;
  try {
    const [mediaRes, authRes] = await Promise.all([
      listMediaServers(),
      getAuthSettings().catch(() => null),
    ]);
    const compatible = (mediaRes ?? []).filter(
      (s) => s.server_type === 'jellyfin' || s.server_type === 'emby',
    );
    servers.value = compatible;

    if (compatible.length === 0) {
      selectedServerId.value = '';
      return;
    }

    const configuredUrl = normalizeBaseUrl(authRes?.jellyfin?.server_url);
    const matched = configuredUrl
      ? compatible.find((s) => normalizeBaseUrl(s.base_url) === configuredUrl)
      : undefined;
    selectedServerId.value = String((matched ?? compatible[0]!).id);
  } catch (err) {
    modalError.value = errorMessage(err, 'Unable to load Jellyfin / Emby servers.');
    loading.value = false;
    return;
  }

  await loadServerUsers();
}

async function loadServerUsers(opts?: {
  preserveError?: boolean;
  keepSelectedIds?: string[];
}): Promise<void> {
  if (!selectedServerId.value) {
    serverUsers.value = [];
    selectedExternalIds.value = [];
    loading.value = false;
    return;
  }
  loading.value = true;
  if (!opts?.preserveError) {
    modalError.value = '';
  }
  try {
    const res = await listJellyfinAuthUsers({
      media_server_id: selectedServerId.value || null,
    });
    const nextServerUsers = res.server_users ?? [];
    const nextLinkedUsers = res.linked_users ?? [];
    const nextMarqueeUsers = res.marquee_users ?? [];
    serverUsers.value = nextServerUsers;
    marqueeUsers.value = nextMarqueeUsers;

    const alreadyLinkedUserIds = new Set(nextLinkedUsers.map((lu) => lu.user_id));
    for (const u of nextServerUsers) {
      if (u.linked_user_id) {
        alreadyLinkedUserIds.add(u.linked_user_id);
      }
    }

    const unlinkedUsers = nextServerUsers.filter((u) => !u.linked_user_id);
    for (const u of unlinkedUsers) {
      if (!rowAction[u.external_id]) {
        const matched = findMatchingMarqueeUser(u, nextMarqueeUsers, alreadyLinkedUserIds);
        rowAction[u.external_id] = matched ? `link:${matched.id}` : 'create';
      }
    }

    if (opts?.keepSelectedIds) {
      const keepSet = new Set(opts.keepSelectedIds);
      selectedExternalIds.value = unlinkedUsers
        .filter((u) => keepSet.has(u.external_id))
        .map((u) => u.external_id);
    } else {
      // Skip pre-selecting disabled Jellyfin/Emby accounts by default.
      selectedExternalIds.value = unlinkedUsers
        .filter((u) => !u.disabled)
        .map((u) => u.external_id);
    }
  } catch (err) {
    modalError.value = errorMessage(err, `Unable to load ${providerLabel.value} server users.`);
  } finally {
    loading.value = false;
  }
}

function toggleSelectUser(externalId: string): void {
  if (selectedExternalIds.value.includes(externalId)) {
    selectedExternalIds.value = selectedExternalIds.value.filter((id) => id !== externalId);
  } else {
    selectedExternalIds.value = [...selectedExternalIds.value, externalId];
  }
}

function selectAllAvailable(): void {
  selectedExternalIds.value = availableToImport.value.map((u) => u.external_id);
}

function clearSelection(): void {
  selectedExternalIds.value = [];
}

async function handleBulkImport(): Promise<void> {
  if (importing.value || selectedExternalIds.value.length === 0) return;
  importing.value = true;
  modalError.value = '';

  const targets = availableToImport.value.filter((u) =>
    selectedExternalIds.value.includes(u.external_id),
  );
  if (targets.length === 0) {
    importing.value = false;
    modalError.value = `No unlinked ${providerLabel.value} users selected.`;
    return;
  }
  const hasPolicyOverrides =
    draft.profileOverrides.length > 0 ||
    String(draft.movie_limit ?? '').trim() !== '' ||
    String(draft.movie_window_days ?? '').trim() !== '' ||
    String(draft.tv_limit ?? '').trim() !== '' ||
    String(draft.tv_window_days ?? '').trim() !== '';

  let createdCount = 0;
  let linkedCount = 0;
  const failures: string[] = [];
  const failedIds: string[] = [];

  for (const u of targets) {
    try {
      const action = rowAction[u.external_id] ?? 'create';
      if (action.startsWith('link:')) {
        const marqueeUserId = action.slice('link:'.length);
        await grantExternalAuthUser(selectedProvider.value, {
          external_id: u.external_id,
          external_username: u.username,
          external_email: u.email ?? null,
          mode: 'link',
          marquee_user_id: marqueeUserId,
          role: null,
        });
        linkedCount += 1;
      } else {
        const granted = await grantExternalAuthUser(selectedProvider.value, {
          external_id: u.external_id,
          external_username: u.username,
          external_email: u.email ?? null,
          mode: 'create',
          marquee_user_id: null,
          role: draft.roleName,
        });
        if (hasPolicyOverrides && granted.user_id) {
          await putUserRequestPolicy(String(granted.user_id), {
            profile_overrides: draft.profileOverrides,
            quota_override: {
              movie_limit: parseOptionalInt(draft.movie_limit),
              movie_window_days: parseOptionalInt(draft.movie_window_days),
              tv_limit: parseOptionalInt(draft.tv_limit),
              tv_window_days: parseOptionalInt(draft.tv_window_days),
            },
          });
        }
        createdCount += 1;
      }
    } catch (err) {
      failedIds.push(u.external_id);
      failures.push(`${u.username}: ${errorMessage(err, 'import failed')}`);
    }
  }

  const totalDone = createdCount + linkedCount;
  importing.value = false;
  if (failures.length > 0) {
    modalError.value =
      totalDone > 0
        ? `Processed ${totalDone} user(s), but ${failures.length} failed: ${failures.join('; ')}`
        : `Failed to import: ${failures.join('; ')}`;
    await loadServerUsers({ preserveError: true, keepSelectedIds: failedIds });
    if (totalDone > 0) {
      emit('imported', totalDone);
    }
    return;
  }

  if (totalDone > 0) {
    emit('imported', totalDone);
    emit('close');
  }
}

watch(
  () => props.open,
  (isOpen) => {
    if (isOpen) {
      void initModal();
    }
  },
);
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="`Import Users from ${providerLabel}`"
    size="lg"
    :busy="importing"
    @close="emit('close')"
  >
    <div class="space-y-4">
      <div
        v-if="modalError"
        role="alert"
        class="flex items-start gap-2 rounded-ui border border-err/40 bg-err-soft px-3 py-2 text-xs text-err"
      >
        <AlertCircle class="h-4 w-4 shrink-0 mt-0.5" />
        <span>{{ modalError }}</span>
      </div>

      <!-- Pick Jellyfin / Emby Server -->
      <div class="rounded-ui border border-border bg-bg p-3.5 space-y-3">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="space-y-0.5">
            <div class="text-xs font-semibold text-fg flex items-center gap-1.5">
              <Server class="h-3.5 w-3.5 text-accent" />
              <span>{{ providerLabel }} Server Users</span>
            </div>
            <p class="text-[11px] text-muted">
              Pull accounts from your configured Jellyfin or Emby server to create new Marquee users or link existing ones.
            </p>
          </div>
          <button
            v-if="servers.length > 0"
            type="button"
            class="btn btn-sm"
            :disabled="loading"
            @click="loadServerUsers()"
          >
            <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': loading }" />
            <span>Refresh</span>
          </button>
        </div>

        <div v-if="servers.length > 1" class="flex flex-wrap items-center gap-2">
          <label class="text-[11px] text-muted font-mono">SERVER</label>
          <select
            v-model="selectedServerId"
            aria-label="Jellyfin or Emby server"
            class="field text-base sm:text-xs sm:w-64"
            @change="loadServerUsers()"
          >
            <option v-for="srv in servers" :key="String(srv.id)" :value="String(srv.id)">
              {{ srv.name }} ({{ srv.server_type === 'emby' ? 'Emby' : 'Jellyfin' }})
            </option>
          </select>
        </div>
        <p v-else-if="!loading && servers.length === 0" class="text-xs text-muted">
          Connect a Jellyfin or Emby server in <strong>Settings → Media Servers</strong> (and save its URL in <strong>Settings → Authentication</strong>) first.
        </p>
      </div>

      <!-- Discovered Users List -->
      <div class="space-y-2">
        <div class="flex items-center justify-between gap-2">
          <div class="micro-label">
            SELECT {{ providerLabel.toUpperCase() }} USERS ({{ selectedExternalIds.length }} / {{ availableToImport.length }})
          </div>
          <div v-if="availableToImport.length > 0" class="flex items-center gap-2 text-[11px] font-mono">
            <button type="button" class="text-accent hover:underline cursor-pointer" @click="selectAllAvailable">
              Select all
            </button>
            <span class="text-muted">·</span>
            <button type="button" class="text-muted hover:text-fg cursor-pointer" @click="clearSelection">
              Clear
            </button>
          </div>
        </div>

        <div v-if="loading" class="py-8 flex items-center justify-center gap-2 text-xs font-mono text-muted">
          <Loader2 class="h-4 w-4 animate-spin" />
          <span>Loading {{ providerLabel }} users…</span>
        </div>

        <div
          v-else-if="availableToImport.length === 0"
          class="rounded-ui border border-dashed border-border bg-bg p-6 text-center space-y-1"
        >
          <Users class="h-5 w-5 mx-auto text-muted" />
          <p class="text-xs text-muted">
            <template v-if="alreadyLinkedCount > 0">
              All {{ alreadyLinkedCount }} discovered {{ providerLabel }} user(s) are already in Marquee.
            </template>
            <template v-else-if="servers.length > 0">
              No unlinked users returned from {{ providerLabel }}. Click <strong>Refresh</strong> to retry.
            </template>
            <template v-else>
              No Jellyfin or Emby servers configured yet.
            </template>
          </p>
        </div>

        <div
          v-else
          class="max-h-56 overflow-y-auto divide-y divide-border rounded-ui border border-border bg-bg"
        >
          <div
            v-for="u in availableToImport"
            :key="u.external_id"
            class="flex flex-col sm:flex-row sm:items-center justify-between gap-2 px-3 py-2 hover:bg-card transition-colors"
          >
            <label class="flex items-center gap-2.5 min-w-0 cursor-pointer flex-1">
              <input
                type="checkbox"
                class="h-4 w-4 accent-accent shrink-0"
                :checked="selectedExternalIds.includes(u.external_id)"
                @change="toggleSelectUser(u.external_id)"
              />
              <div class="min-w-0 flex-1">
                <div class="flex flex-wrap items-center gap-1.5 min-w-0">
                  <span class="text-xs font-medium text-fg truncate">{{ u.username }}</span>
                  <span
                    v-if="u.is_admin"
                    class="rounded-chip border border-accent/40 bg-accent-soft px-1.5 py-0.5 font-mono text-[10px] text-accent shrink-0"
                  >
                    SERVER ADMIN
                  </span>
                  <span
                    v-if="u.disabled"
                    class="rounded-chip border border-warn/40 bg-warn-soft px-1.5 py-0.5 font-mono text-[10px] text-warn shrink-0"
                  >
                    DISABLED
                  </span>
                </div>
                <div v-if="u.email" class="text-[11px] text-muted truncate">{{ u.email }}</div>
              </div>
            </label>
            <select
              v-model="rowAction[u.external_id]"
              :aria-label="`Import action for ${u.username}`"
              class="field w-full sm:w-auto sm:max-w-[14rem] min-w-0 text-base sm:text-xs shrink-0"
            >
              <option value="create">Create new ({{ draft.roleName }})</option>
              <optgroup v-if="marqueeUsers.length > 0" label="Link to Existing User">
                <option v-for="mu in marqueeUsers" :key="mu.id" :value="`link:${mu.id}`">
                  Link → {{ mu.username }}
                </option>
              </optgroup>
            </select>
          </div>
        </div>

        <p v-if="alreadyLinkedCount > 0" class="text-[11px] text-muted flex items-center gap-1">
          <CheckCircle2 class="h-3 w-3 text-ok shrink-0" />
          <span>{{ alreadyLinkedCount }} {{ providerLabel }} user(s) already linked and hidden from import list.</span>
        </p>
      </div>

      <!-- Role & Starting Request Policy -->
      <div class="pt-2 border-t border-border space-y-3">
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <div class="space-y-1">
            <label class="text-xs font-medium text-fg">Requester Role</label>
            <select
              v-if="roleOptions.length > 1"
              v-model="draft.roleName"
              aria-label="Assigned role for imported users"
              class="field w-full text-base sm:text-sm"
            >
              <option v-for="r in roleOptions" :key="r" :value="r">{{ r }}</option>
            </select>
            <div v-else class="field w-full text-base sm:text-sm bg-obi text-fg flex items-center">
              {{ draft.roleName }}
            </div>
          </div>
          <div class="space-y-1">
            <label class="text-xs font-medium text-fg">Allowed Request Profiles</label>
            <ProfileGrantsPicker
              mode="user"
              :profiles="profiles"
              :inherited-grants="selectedRolePolicy?.profile_grants ?? []"
              :user-overrides="draft.profileOverrides"
              :role-label="draft.roleName"
              @update:user-overrides="draft.profileOverrides = $event"
            />
          </div>
        </div>

        <div class="space-y-1.5">
          <div class="micro-label">REQUEST LIMITS</div>
          <QuotaLimitEditor
            v-model:movie-limit="draft.movie_limit"
            v-model:movie-window-days="draft.movie_window_days"
            v-model:tv-limit="draft.tv_limit"
            v-model:tv-window-days="draft.tv_window_days"
            :tv-quota-mode="tvQuotaMode"
            :inherit-label="`Uses ${draft.roleName} / global default`"
          />
        </div>
      </div>
    </div>

    <template #footer>
      <div class="flex justify-end gap-2">
        <button type="button" class="btn" :disabled="importing" @click="emit('close')">
          Cancel
        </button>
        <button
          type="button"
          class="btn btn-primary"
          :disabled="importing || selectedExternalIds.length === 0"
          @click="handleBulkImport"
        >
          <Loader2 v-if="importing" class="h-3.5 w-3.5 animate-spin" />
          <span>{{ submitActionLabel }}</span>
        </button>
      </div>
    </template>
  </ArchitecturalModal>
</template>
