<script setup lang="ts">
/**
 * Modal for discovering shared Plex server friends and bulk-importing or inviting them
 * into Marquee with snapshotted roles, profile grants, and quotas.
 */
import { computed, onBeforeUnmount, reactive, ref, watch } from 'vue';
import {
  AlertCircle,
  CheckCircle2,
  ExternalLink,
  KeyRound,
  Loader2,
  RefreshCw,
  Server,
  Users,
} from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import ProfileGrantsPicker from '@/components/settings/requests/ProfileGrantsPicker.vue';
import QuotaLimitEditor from '@/components/settings/requests/QuotaLimitEditor.vue';
import { pollPlexPin, startPlexPin, type DiscoveredPlexServer } from '@/api/integrations';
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
  listPlexAuthUsers,
  type ExternalServerUserResponse,
  type MarqueeUserOptionResponse,
} from '@/api/settings';
import { errorMessage } from '@/lib/api';
import { isSafeHttpUrl } from '@/lib/navigation';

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
const plexPolling = ref(false);
const plexAuthUrl = ref<string | null>(null);
const plexDiscoveryToken = ref<string | null>(null);
const plexServers = ref<DiscoveredPlexServer[]>([]);
const selectedMachineId = ref('');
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
  plex_auto_request_movies: false,
  plex_auto_request_tv: false,
});

let pollTimer: ReturnType<typeof setInterval> | null = null;
let pollSeq = 0;
let isDisposed = false;

function stopPolling(): void {
  pollSeq += 1;
  if (pollTimer) {
    clearInterval(pollTimer);
    pollTimer = null;
  }
  plexPolling.value = false;
  plexAuthUrl.value = null;
}

onBeforeUnmount(() => {
  isDisposed = true;
  stopPolling();
});

const availableToImport = computed(() =>
  serverUsers.value.filter((u) => !u.linked_user_id),
);

const alreadyLinkedCount = computed(() =>
  serverUsers.value.filter((u) => Boolean(u.linked_user_id)).length,
);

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

const selectedRolePolicy = computed(() =>
  props.rolePolicies.find((r) => r.role_name === draft.roleName) ?? null,
);

const roleOptions = computed(() => {
  const names = props.rolePolicies.map((r) => r.role_name);
  return names.length > 0 ? names : ['Requester'];
});

function parseOptionalInt(raw: string | number | null | undefined): number | null {
  const trimmed = String(raw ?? '').trim();
  if (!trimmed) return null;
  const n = Number(trimmed);
  return Number.isFinite(n) ? Math.trunc(n) : null;
}

async function initModal(): Promise<void> {
  modalError.value = '';
  selectedExternalIds.value = [];
  for (const key of Object.keys(rowAction)) {
    delete rowAction[key];
  }
  draft.roleName = roleOptions.value.includes('Requester') ? 'Requester' : roleOptions.value[0] ?? 'Requester';
  draft.profileOverrides = [];
  draft.movie_limit = '';
  draft.movie_window_days = '';
  draft.tv_limit = '';
  draft.tv_window_days = '';
  draft.plex_auto_request_movies = false;
  draft.plex_auto_request_tv = false;

  try {
    const authCfg = await getAuthSettings();
    const firstId = authCfg.plex?.allowed_machine_ids?.[0] ?? '';
    if (firstId && !selectedMachineId.value) {
      selectedMachineId.value = firstId;
    }
  } catch {
    // non-fatal
  }

  await loadServerUsers();
}

async function loadServerUsers(opts?: {
  preserveError?: boolean;
  keepSelectedIds?: string[];
}): Promise<void> {
  loading.value = true;
  if (!opts?.preserveError) {
    modalError.value = '';
  }
  try {
    const res = await listPlexAuthUsers({
      discovery_token: plexDiscoveryToken.value,
      machine_id: selectedMachineId.value || null,
    });
    if (plexDiscoveryToken.value) {
      plexDiscoveryToken.value = null;
    }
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
      selectedExternalIds.value = unlinkedUsers.map((u) => u.external_id);
    }
  } catch (err) {
    modalError.value = errorMessage(err, 'Unable to load Plex server users.');
  } finally {
    loading.value = false;
  }
}

async function beginDiscovery(): Promise<void> {
  stopPolling();
  const seq = pollSeq;
  modalError.value = '';
  plexPolling.value = true;
  try {
    const pin = await startPlexPin();
    if (isDisposed || seq !== pollSeq || !props.open) return;
    if (!isSafeHttpUrl(pin.auth_url)) {
      throw new Error('Server returned an unsafe Plex authentication URL.');
    }
    plexAuthUrl.value = pin.auth_url;
    window.open(pin.auth_url, '_blank', 'noopener,noreferrer');

    const startedAt = Date.now();
    let pollInFlight = false;
    pollTimer = setInterval(async () => {
      if (isDisposed || seq !== pollSeq || !props.open) {
        stopPolling();
        return;
      }
      if (pollInFlight) return;
      if (Date.now() - startedAt > 180_000) {
        stopPolling();
        modalError.value = 'Plex sign-in timed out. Please try again.';
        return;
      }
      pollInFlight = true;
      try {
        const res = await pollPlexPin(pin.pin_id);
        if (isDisposed || seq !== pollSeq || !props.open) return;
        if (res.status === 'authenticated') {
          stopPolling();
          plexDiscoveryToken.value = res.discovery_token;
          plexServers.value = res.servers ?? [];
          if (
            plexServers.value.length > 0 &&
            !plexServers.value.some((s) => s.machine_id === selectedMachineId.value)
          ) {
            selectedMachineId.value = plexServers.value[0]!.machine_id;
          } else if (plexServers.value.length === 0) {
            selectedMachineId.value = '';
          }
          await loadServerUsers();
        }
      } catch (err) {
        if (isDisposed || seq !== pollSeq || !props.open) return;
        stopPolling();
        modalError.value = errorMessage(err, 'Plex sign-in failed.');
      } finally {
        pollInFlight = false;
      }
    }, 2000);
  } catch (err) {
    if (isDisposed || seq !== pollSeq || !props.open) return;
    stopPolling();
    modalError.value = errorMessage(err, 'Unable to start Plex discovery.');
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
    modalError.value = 'No unlinked Plex users selected.';
    return;
  }
  const hasPolicyOverrides =
    draft.profileOverrides.length > 0 ||
    String(draft.movie_limit ?? '').trim() !== '' ||
    String(draft.movie_window_days ?? '').trim() !== '' ||
    String(draft.tv_limit ?? '').trim() !== '' ||
    String(draft.tv_window_days ?? '').trim() !== '' ||
    draft.plex_auto_request_movies ||
    draft.plex_auto_request_tv;

  let createdCount = 0;
  let linkedCount = 0;
  const failures: string[] = [];
  const failedIds: string[] = [];

  for (const u of targets) {
    try {
      const action = rowAction[u.external_id] ?? 'create';
      if (action.startsWith('link:')) {
        const marqueeUserId = action.slice('link:'.length);
        await grantExternalAuthUser('plex', {
          external_id: u.external_id,
          external_username: u.username,
          external_email: u.email ?? null,
          mode: 'link',
          marquee_user_id: marqueeUserId,
          role: null,
        });
        linkedCount += 1;
      } else {
        const granted = await grantExternalAuthUser('plex', {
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
            plex_auto_request_movies: draft.plex_auto_request_movies,
            plex_auto_request_tv: draft.plex_auto_request_tv,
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
    } else {
      stopPolling();
    }
  },
);
</script>

<template>
  <ArchitecturalModal
    :open="open"
    title="Import Users from Plex"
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

      <!-- Discover / Pick Plex Server -->
      <div class="rounded-ui border border-border bg-bg p-3.5 space-y-3">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="space-y-0.5">
            <div class="text-xs font-semibold text-fg flex items-center gap-1.5">
              <Server class="h-3.5 w-3.5 text-accent" />
              <span>Plex Server Users</span>
            </div>
            <p class="text-[11px] text-muted">
              <template v-if="serverUsers.length > 0 && !plexDiscoveryToken">
                Loaded from your existing Plex connection. Refresh or switch accounts if needed.
              </template>
              <template v-else>
                Sign in with your Plex owner account to fetch shared friends and import them directly.
              </template>
            </p>
          </div>
          <div class="flex items-center gap-2">
            <button
              type="button"
              class="btn btn-sm"
              :class="serverUsers.length === 0 ? 'btn-primary' : ''"
              :disabled="plexPolling"
              @click="beginDiscovery"
            >
              <Loader2 v-if="plexPolling" class="h-3.5 w-3.5 animate-spin" />
              <KeyRound v-else class="h-3.5 w-3.5" />
              <span>
                {{
                  plexPolling
                    ? 'Waiting for Plex…'
                    : serverUsers.length > 0
                      ? 'Switch Plex Account'
                      : 'Sign in with Plex'
                }}
              </span>
            </button>
            <button
              v-if="plexDiscoveryToken || selectedMachineId || serverUsers.length > 0"
              type="button"
              class="btn btn-sm"
              :disabled="loading"
              @click="loadServerUsers()"
            >
              <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': loading }" />
              <span>Refresh</span>
            </button>
          </div>
        </div>

        <div
          v-if="plexPolling && plexAuthUrl && isSafeHttpUrl(plexAuthUrl)"
          class="flex flex-wrap items-center justify-between gap-2 rounded-ui border border-border bg-card px-3 py-2 text-xs"
        >
          <span class="text-muted">Complete sign-in in the Plex tab to load your server users.</span>
          <a
            :href="plexAuthUrl"
            target="_blank"
            rel="noopener noreferrer"
            class="inline-flex items-center gap-1 font-medium text-accent hover:underline"
          >
            <span>Open Plex Auth</span>
            <ExternalLink class="h-3 w-3" />
          </a>
        </div>

        <div v-if="plexServers.length > 1" class="flex flex-wrap items-center gap-2">
          <label class="text-[11px] text-muted font-mono">SERVER</label>
          <select
            v-model="selectedMachineId" aria-label="Plex server"
            class="field text-base sm:text-xs sm:w-64"
            @change="loadServerUsers()"
          >
            <option v-for="srv in plexServers" :key="srv.machine_id" :value="srv.machine_id">
              {{ srv.name }} {{ srv.owned ? '(Owned)' : '' }}
            </option>
          </select>
        </div>
      </div>

      <!-- Discovered Friends List -->
      <div class="space-y-2">
        <div class="flex items-center justify-between gap-2">
          <div class="micro-label">
            SELECT PLEX FRIENDS ({{ selectedExternalIds.length }} / {{ availableToImport.length }})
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
          <span>Loading Plex users…</span>
        </div>

        <div
          v-else-if="availableToImport.length === 0"
          class="rounded-ui border border-dashed border-border bg-bg p-6 text-center space-y-1"
        >
          <Users class="h-5 w-5 mx-auto text-muted" />
          <p class="text-xs text-muted">
            <template v-if="alreadyLinkedCount > 0">
              All {{ alreadyLinkedCount }} discovered Plex user(s) are already in Marquee.
            </template>
            <template v-else>
              Click <strong>Sign in with Plex</strong> above to discover friends shared on your Plex server.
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
                <div class="flex items-center gap-1.5 min-w-0">
                  <span class="text-xs font-medium text-fg truncate">{{ u.username }}</span>
                  <span
                    v-if="u.is_owner"
                    class="rounded-chip border border-accent/40 bg-accent-soft px-1.5 py-0.5 font-mono text-[10px] text-accent shrink-0"
                  >
                    Owner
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
          <span>{{ alreadyLinkedCount }} Plex user(s) already linked and hidden from import list.</span>
        </p>
      </div>

      <!-- Role & Starting Request Policy -->
      <div class="pt-2 border-t border-border space-y-3">
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <div class="space-y-1">
            <label class="text-xs font-medium text-fg">Requester Role</label>
            <select
              v-if="roleOptions.length > 1"
              v-model="draft.roleName" aria-label="Assigned role for imported users"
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

        <div class="flex flex-wrap gap-4">
          <label class="flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="draft.plex_auto_request_movies" type="checkbox" class="h-4 w-4 accent-accent" />
            <span>Auto-request Plex Watchlist Movies</span>
          </label>
          <label class="flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="draft.plex_auto_request_tv" type="checkbox" class="h-4 w-4 accent-accent" />
            <span>Auto-request Plex Watchlist TV</span>
          </label>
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
