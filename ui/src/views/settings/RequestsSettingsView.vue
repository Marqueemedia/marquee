<script setup lang="ts">
import { computed, onMounted, reactive, ref } from 'vue';
import { RouterLink } from 'vue-router';
import {
  AlertCircle,
  CheckCircle2,
  Film,
  Loader2,
  Pencil,
  Save,
  Shield,
  Sliders,
  Tv,
  Users,
} from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import type { PageTabItem } from '@/components/primitives/types';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import {
  getRequestSettings,
  listRoleRequestPolicies,
  listUserRequestPolicies,
  putRoleRequestPolicy,
  putUserRequestPolicy,
  updateRequestSettings,
  type RoleProfileGrantSpec,
  type RoleRequestPolicyResponse,
  type TvQuotaMode,
  type UserProfileGrantOverrideSpec,
  type UserRequestPolicyResponse,
} from '@/api/requests';
import { errorMessage } from '@/lib/api';

type SettingsTabId = 'general' | 'roles' | 'users';
type GrantAutoMode = 'inherit' | 'auto' | 'manual';
type UserProfileMode = 'inherit' | 'grant_inherit' | 'grant_auto' | 'grant_manual' | 'deny';

const activeTab = ref<SettingsTabId>('general');
const loading = ref(true);
const loadError = ref('');
const feedback = ref('');
const actionError = ref('');

const profiles = ref<QualityProfileResponse[]>([]);
const rolePolicies = ref<RoleRequestPolicyResponse[]>([]);
const userPolicies = ref<UserRequestPolicyResponse[]>([]);

// General form
const savingGeneral = ref(false);
const generalForm = reactive({
  enabled: true,
  movie_limit: 0,
  movie_window_days: 7,
  tv_limit: 0,
  tv_window_days: 7,
  tv_quota_mode: 'series' as TvQuotaMode,
  allow_requester_note: true,
  auto_search_on_approve: true,
  plex_watchlist_sync_enabled: false,
  plex_watchlist_sync_interval_secs: 1800,
});

// Role policy edit modal
const editingRole = ref<RoleRequestPolicyResponse | null>(null);
const savingRole = ref(false);
const roleModalError = ref('');
const roleDraft = reactive({
  movieGrants: {} as Record<string, GrantAutoMode | 'none'>,
  seriesGrants: {} as Record<string, GrantAutoMode | 'none'>,
  animeGrants: {} as Record<string, GrantAutoMode | 'none'>,
  movie_limit: '' as string,
  movie_window_days: '' as string,
  tv_limit: '' as string,
  tv_window_days: '' as string,
});

// User override edit modal
const userSearch = ref('');
const editingUser = ref<UserRequestPolicyResponse | null>(null);
const savingUser = ref(false);
const userModalError = ref('');
const userDraft = reactive({
  movieOverrides: {} as Record<string, UserProfileMode>,
  seriesOverrides: {} as Record<string, UserProfileMode>,
  animeOverrides: {} as Record<string, UserProfileMode>,
  movie_limit: '' as string,
  movie_window_days: '' as string,
  tv_limit: '' as string,
  tv_window_days: '' as string,
  plex_auto_request_movies: false,
  plex_auto_request_tv: false,
});

const movieProfiles = computed(() =>
  profiles.value.filter((p) => p.media_type === 'movie' || p.media_type === 'any'),
);
const seriesProfiles = computed(() =>
  profiles.value.filter((p) => p.media_type === 'series' || p.media_type === 'any'),
);
const animeProfiles = computed(() =>
  profiles.value.filter(
    (p) => p.media_type === 'anime' || p.media_type === 'series' || p.media_type === 'any',
  ),
);

const filteredUsers = computed(() => {
  const q = userSearch.value.trim().toLowerCase();
  if (!q) return userPolicies.value;
  return userPolicies.value.filter(
    (u) =>
      u.username.toLowerCase().includes(q) ||
      u.roles.some((r) => r.toLowerCase().includes(q)),
  );
});

const tabs = computed<PageTabItem[]>(() => [
  { id: 'general', label: 'General & Defaults' },
  { id: 'roles', label: 'Role Policies', badge: rolePolicies.value.length || null },
  { id: 'users', label: 'User Overrides', badge: userPolicies.value.length || null },
]);

function profileName(id: string | number): string {
  return profiles.value.find((p) => String(p.id) === String(id))?.name ?? `Profile #${id}`;
}

function parseOptionalInt(raw: string): number | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const n = Number(trimmed);
  return Number.isFinite(n) ? Math.trunc(n) : null;
}

function formatQuotaSummary(
  limit: number | null | undefined,
  windowDays: number | null | undefined,
  fallbackLabel = 'Inherit',
): string {
  if (limit == null && windowDays == null) return fallbackLabel;
  const limStr = limit == null ? 'inherit' : limit === 0 ? 'unlimited' : String(limit);
  const winStr = windowDays == null ? '' : ` / ${windowDays}d`;
  return `${limStr}${winStr}`;
}

async function loadAll(): Promise<void> {
  loading.value = true;
  loadError.value = '';
  try {
    const [cfg, profs, rolesRes, usersRes] = await Promise.all([
      getRequestSettings(),
      listQualityProfiles(),
      listRoleRequestPolicies(),
      listUserRequestPolicies(),
    ]);
    generalForm.enabled = cfg.enabled;
    generalForm.movie_limit = cfg.movie_limit;
    generalForm.movie_window_days = cfg.movie_window_days;
    generalForm.tv_limit = cfg.tv_limit;
    generalForm.tv_window_days = cfg.tv_window_days;
    generalForm.tv_quota_mode = cfg.tv_quota_mode;
    generalForm.allow_requester_note = cfg.allow_requester_note;
    generalForm.auto_search_on_approve = cfg.auto_search_on_approve;
    generalForm.plex_watchlist_sync_enabled = cfg.plex_watchlist_sync_enabled;
    generalForm.plex_watchlist_sync_interval_secs = cfg.plex_watchlist_sync_interval_secs;
    profiles.value = profs;
    rolePolicies.value = rolesRes;
    userPolicies.value = usersRes;
  } catch (err) {
    loadError.value = errorMessage(err, 'Failed to load request settings.');
  } finally {
    loading.value = false;
  }
}

async function saveGeneral(): Promise<void> {
  savingGeneral.value = true;
  actionError.value = '';
  feedback.value = '';
  try {
    await updateRequestSettings({
      enabled: generalForm.enabled,
      movie_limit: Math.max(0, Math.trunc(Number(generalForm.movie_limit) || 0)),
      movie_window_days: Math.max(1, Math.trunc(Number(generalForm.movie_window_days) || 7)),
      tv_limit: Math.max(0, Math.trunc(Number(generalForm.tv_limit) || 0)),
      tv_window_days: Math.max(1, Math.trunc(Number(generalForm.tv_window_days) || 7)),
      tv_quota_mode: generalForm.tv_quota_mode,
      allow_requester_note: generalForm.allow_requester_note,
      auto_search_on_approve: generalForm.auto_search_on_approve,
      plex_watchlist_sync_enabled: generalForm.plex_watchlist_sync_enabled,
      plex_watchlist_sync_interval_secs: Math.max(
        300,
        Math.trunc(Number(generalForm.plex_watchlist_sync_interval_secs) || 1800),
      ),
    });
    feedback.value = 'Saved global request settings.';
  } catch (err) {
    actionError.value = errorMessage(err, 'Failed to save global request settings.');
  } finally {
    savingGeneral.value = false;
  }
}

function openRoleEditor(role: RoleRequestPolicyResponse): void {
  editingRole.value = role;
  roleModalError.value = '';
  const mapFor = (
    mediaType: 'movie' | 'series' | 'anime',
    list: QualityProfileResponse[],
  ): Record<string, GrantAutoMode | 'none'> => {
    const map: Record<string, GrantAutoMode | 'none'> = {};
    for (const p of list) map[String(p.id)] = 'none';
    for (const g of role.profile_grants) {
      if (g.media_type === mediaType) {
        map[String(g.quality_profile_id)] =
          g.auto_approve === true ? 'auto' : g.auto_approve === false ? 'manual' : 'inherit';
      }
    }
    return map;
  };
  roleDraft.movieGrants = mapFor('movie', movieProfiles.value);
  roleDraft.seriesGrants = mapFor('series', seriesProfiles.value);
  roleDraft.animeGrants = mapFor('anime', animeProfiles.value);
  roleDraft.movie_limit = role.quota.movie_limit != null ? String(role.quota.movie_limit) : '';
  roleDraft.movie_window_days =
    role.quota.movie_window_days != null ? String(role.quota.movie_window_days) : '';
  roleDraft.tv_limit = role.quota.tv_limit != null ? String(role.quota.tv_limit) : '';
  roleDraft.tv_window_days =
    role.quota.tv_window_days != null ? String(role.quota.tv_window_days) : '';
}

async function saveRolePolicy(): Promise<void> {
  if (!editingRole.value || savingRole.value) return;
  savingRole.value = true;
  roleModalError.value = '';
  feedback.value = '';
  const grants: RoleProfileGrantSpec[] = [];
  const collect = (
    mediaType: 'movie' | 'series' | 'anime',
    map: Record<string, GrantAutoMode | 'none'>,
  ) => {
    for (const [pid, mode] of Object.entries(map)) {
      if (mode === 'none') continue;
      grants.push({
        media_type: mediaType,
        quality_profile_id: pid,
        auto_approve: mode === 'auto' ? true : mode === 'manual' ? false : null,
      });
    }
  };
  collect('movie', roleDraft.movieGrants);
  collect('series', roleDraft.seriesGrants);
  collect('anime', roleDraft.animeGrants);

  try {
    await putRoleRequestPolicy(String(editingRole.value.role_id), {
      profile_grants: grants,
      quota: {
        movie_limit: parseOptionalInt(roleDraft.movie_limit),
        movie_window_days: parseOptionalInt(roleDraft.movie_window_days),
        tv_limit: parseOptionalInt(roleDraft.tv_limit),
        tv_window_days: parseOptionalInt(roleDraft.tv_window_days),
      },
    });
    const roleName = editingRole.value.role_name;
    editingRole.value = null;
    feedback.value = `Updated request policy for role "${roleName}".`;
    await loadAll();
  } catch (err) {
    roleModalError.value = errorMessage(err, 'Failed to save role policy.');
  } finally {
    savingRole.value = false;
  }
}

function openUserEditor(u: UserRequestPolicyResponse): void {
  editingUser.value = u;
  userModalError.value = '';
  const mapFor = (
    mediaType: 'movie' | 'series' | 'anime',
    list: QualityProfileResponse[],
  ): Record<string, UserProfileMode> => {
    const map: Record<string, UserProfileMode> = {};
    for (const p of list) map[String(p.id)] = 'inherit';
    for (const ov of u.profile_overrides) {
      if (ov.media_type === mediaType) {
        if (ov.effect === 'deny') {
          map[String(ov.quality_profile_id)] = 'deny';
        } else {
          map[String(ov.quality_profile_id)] =
            ov.auto_approve === true
              ? 'grant_auto'
              : ov.auto_approve === false
                ? 'grant_manual'
                : 'grant_inherit';
        }
      }
    }
    return map;
  };
  userDraft.movieOverrides = mapFor('movie', movieProfiles.value);
  userDraft.seriesOverrides = mapFor('series', seriesProfiles.value);
  userDraft.animeOverrides = mapFor('anime', animeProfiles.value);
  userDraft.movie_limit =
    u.quota_override.movie_limit != null ? String(u.quota_override.movie_limit) : '';
  userDraft.movie_window_days =
    u.quota_override.movie_window_days != null ? String(u.quota_override.movie_window_days) : '';
  userDraft.tv_limit = u.quota_override.tv_limit != null ? String(u.quota_override.tv_limit) : '';
  userDraft.tv_window_days =
    u.quota_override.tv_window_days != null ? String(u.quota_override.tv_window_days) : '';
  userDraft.plex_auto_request_movies = u.plex_auto_request_movies;
  userDraft.plex_auto_request_tv = u.plex_auto_request_tv;
}

async function saveUserPolicy(): Promise<void> {
  if (!editingUser.value || savingUser.value) return;
  savingUser.value = true;
  userModalError.value = '';
  feedback.value = '';

  const overrides: UserProfileGrantOverrideSpec[] = [];
  const collect = (
    mediaType: 'movie' | 'series' | 'anime',
    map: Record<string, UserProfileMode>,
  ) => {
    for (const [pid, mode] of Object.entries(map)) {
      if (mode === 'inherit') continue;
      if (mode === 'deny') {
        overrides.push({
          media_type: mediaType,
          quality_profile_id: pid,
          effect: 'deny',
          auto_approve: null,
        });
      } else {
        overrides.push({
          media_type: mediaType,
          quality_profile_id: pid,
          effect: 'grant',
          auto_approve:
            mode === 'grant_auto' ? true : mode === 'grant_manual' ? false : null,
        });
      }
    }
  };
  collect('movie', userDraft.movieOverrides);
  collect('series', userDraft.seriesOverrides);
  collect('anime', userDraft.animeOverrides);

  try {
    await putUserRequestPolicy(String(editingUser.value.user_id), {
      profile_overrides: overrides,
      quota_override: {
        movie_limit: parseOptionalInt(userDraft.movie_limit),
        movie_window_days: parseOptionalInt(userDraft.movie_window_days),
        tv_limit: parseOptionalInt(userDraft.tv_limit),
        tv_window_days: parseOptionalInt(userDraft.tv_window_days),
      },
      plex_auto_request_movies: userDraft.plex_auto_request_movies,
      plex_auto_request_tv: userDraft.plex_auto_request_tv,
    });
    const uname = editingUser.value.username;
    editingUser.value = null;
    feedback.value = `Updated request overrides for "${uname}".`;
    await loadAll();
  } catch (err) {
    userModalError.value = errorMessage(err, 'Failed to save user overrides.');
  } finally {
    savingUser.value = false;
  }
}

onMounted(() => void loadAll());
</script>

<template>
  <div class="space-y-4 max-w-5xl min-w-0">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <p class="text-sm text-muted">
        Configure media request defaults, which quality profiles each role can request, rolling
        movie &amp; TV quotas, and per-user overrides.
      </p>
      <RouterLink
        to="/settings/iam"
        class="inline-flex items-center gap-1.5 text-xs font-medium text-accent hover:underline shrink-0"
      >
        <Shield class="h-3.5 w-3.5" />
        <span>Users &amp; RBAC Roles →</span>
      </RouterLink>
    </div>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="Request settings tabs" />

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <div
      v-if="actionError || loadError"
      class="flex items-start gap-2 border border-err/40 bg-err-soft text-err px-3.5 py-2 rounded-ui text-xs"
      role="alert"
    >
      <AlertCircle class="h-4 w-4 shrink-0 mt-0.5" />
      <span>{{ actionError || loadError }}</span>
    </div>

    <div v-if="loading" class="py-12 flex items-center justify-center gap-2 text-xs font-mono text-muted">
      <Loader2 class="h-4 w-4 animate-spin" />
      <span>Loading request configuration…</span>
    </div>

    <!-- Tab 1: General & Defaults -->
    <form
      v-else-if="activeTab === 'general'"
      class="space-y-4 rounded-ui border border-border bg-card p-4 sm:p-5"
      @submit.prevent="saveGeneral"
    >
      <div class="flex items-center gap-2 text-sm font-semibold text-fg">
        <Sliders class="h-4 w-4 text-accent" />
        <span>Global Request Defaults</span>
      </div>

      <div class="grid grid-cols-1 gap-3 sm:grid-cols-2">
        <label class="flex items-center justify-between gap-3 rounded-ui border border-border bg-bg p-3 cursor-pointer">
          <div>
            <div class="text-xs font-semibold text-fg">Enable Media Requests</div>
            <div class="text-[11px] text-muted">Allow users with requests.create to submit requests.</div>
          </div>
          <input v-model="generalForm.enabled" type="checkbox" class="h-4 w-4 accent-accent shrink-0" />
        </label>

        <label class="flex items-center justify-between gap-3 rounded-ui border border-border bg-bg p-3 cursor-pointer">
          <div>
            <div class="text-xs font-semibold text-fg">Auto-Search on Approval</div>
            <div class="text-[11px] text-muted">Trigger an indexer search immediately when a request is approved.</div>
          </div>
          <input v-model="generalForm.auto_search_on_approve" type="checkbox" class="h-4 w-4 accent-accent shrink-0" />
        </label>

        <label class="flex items-center justify-between gap-3 rounded-ui border border-border bg-bg p-3 cursor-pointer">
          <div>
            <div class="text-xs font-semibold text-fg">Allow Requester Notes</div>
            <div class="text-[11px] text-muted">Let requesters attach an optional note when submitting.</div>
          </div>
          <input v-model="generalForm.allow_requester_note" type="checkbox" class="h-4 w-4 accent-accent shrink-0" />
        </label>

        <label class="flex items-center justify-between gap-3 rounded-ui border border-border bg-bg p-3 cursor-pointer">
          <div>
            <div class="text-xs font-semibold text-fg">Plex Watchlist Sync</div>
            <div class="text-[11px] text-muted">Enable background Plex Watchlist syncing for linked users.</div>
          </div>
          <input v-model="generalForm.plex_watchlist_sync_enabled" type="checkbox" class="h-4 w-4 accent-accent shrink-0" />
        </label>
      </div>

      <!-- Rolling Quota Defaults -->
      <div class="pt-2 border-t border-border space-y-3">
        <div class="text-xs font-semibold text-fg">Default Rolling Quotas (0 = Unlimited)</div>
        <div class="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-4">
          <div class="space-y-1">
            <label for="req-movie-limit" class="text-xs text-muted">Movie Cap</label>
            <input
              id="req-movie-limit"
              v-model.number="generalForm.movie_limit"
              type="number"
              min="0"
              class="field text-base sm:text-sm"
            />
          </div>
          <div class="space-y-1">
            <label for="req-movie-window" class="text-xs text-muted">Movie Window (days)</label>
            <input
              id="req-movie-window"
              v-model.number="generalForm.movie_window_days"
              type="number"
              min="1"
              max="365"
              class="field text-base sm:text-sm"
            />
          </div>
          <div class="space-y-1">
            <label for="req-tv-limit" class="text-xs text-muted">TV / Anime Cap</label>
            <input
              id="req-tv-limit"
              v-model.number="generalForm.tv_limit"
              type="number"
              min="0"
              class="field text-base sm:text-sm"
            />
          </div>
          <div class="space-y-1">
            <label for="req-tv-window" class="text-xs text-muted">TV Window (days)</label>
            <input
              id="req-tv-window"
              v-model.number="generalForm.tv_window_days"
              type="number"
              min="1"
              max="365"
              class="field text-base sm:text-sm"
            />
          </div>
        </div>

        <div class="grid grid-cols-1 gap-3 sm:grid-cols-2">
          <div class="space-y-1">
            <label for="req-tv-mode" class="text-xs text-muted">TV Quota Mode</label>
            <select
              id="req-tv-mode"
              v-model="generalForm.tv_quota_mode"
              class="field text-base sm:text-sm"
            >
              <option value="series">Per Series Request (1 show = 1 slot)</option>
              <option value="season">Per Season Requested (1 season = 1 slot)</option>
            </select>
          </div>
          <div class="space-y-1">
            <label for="req-plex-interval" class="text-xs text-muted">Plex Watchlist Sync Interval (secs)</label>
            <input
              id="req-plex-interval"
              v-model.number="generalForm.plex_watchlist_sync_interval_secs"
              type="number"
              min="300"
              max="86400"
              class="field text-base sm:text-sm"
            />
          </div>
        </div>
      </div>

      <div class="flex justify-end pt-2">
        <button type="submit" class="btn btn-primary" :disabled="savingGeneral">
          <Loader2 v-if="savingGeneral" class="h-3.5 w-3.5 animate-spin" />
          <Save v-else class="h-3.5 w-3.5" />
          <span>Save Defaults</span>
        </button>
      </div>
    </form>

    <!-- Tab 2: Role Policies -->
    <section v-else-if="activeTab === 'roles'" class="space-y-3">
      <p class="text-xs text-muted">
        Choose which Quality Profiles each role can request (e.g., 1080p vs 4K) and whether
        requests auto-approve. Admins always have unrestricted profile access and unlimited quotas.
      </p>

      <div class="grid grid-cols-1 gap-3 md:grid-cols-2">
        <article
          v-for="role in rolePolicies"
          :key="String(role.role_id)"
          class="rounded-ui border border-border bg-card p-4 flex flex-col justify-between gap-3"
        >
          <div class="space-y-2.5">
            <div class="flex items-center justify-between gap-2">
              <div class="flex items-center gap-2 min-w-0">
                <Shield class="h-4 w-4 text-accent shrink-0" />
                <h3 class="text-sm font-semibold text-fg truncate">{{ role.role_name }}</h3>
                <span
                  v-if="role.is_system"
                  class="rounded-chip bg-surface-2 px-1.5 py-0.5 font-mono text-[10px] text-muted"
                >
                  Built-in
                </span>
              </div>
              <button
                v-if="role.role_name !== 'Admin'"
                type="button"
                class="btn btn-sm"
                @click="openRoleEditor(role)"
              >
                <Pencil class="h-3 w-3" />
                <span>Configure</span>
              </button>
            </div>

            <p v-if="role.role_name === 'Admin'" class="text-xs text-muted">
              Unrestricted access to all quality profiles with automatic approval and unlimited
              quotas.
            </p>
            <template v-else>
              <div class="space-y-1">
                <div class="micro-label">GRANTED PROFILES</div>
                <div v-if="role.profile_grants.length === 0" class="text-xs text-muted">
                  None — members cannot submit requests unless granted via user overrides.
                </div>
                <div v-else class="flex flex-wrap gap-1.5">
                  <span
                    v-for="g in role.profile_grants"
                    :key="`${g.media_type}-${g.quality_profile_id}`"
                    class="inline-flex items-center gap-1 rounded-chip border border-border bg-bg px-2 py-0.5 font-mono text-[11px] text-fg"
                  >
                    <span class="uppercase text-[10px] text-muted">{{ g.media_type }}:</span>
                    <span>{{ profileName(g.quality_profile_id) }}</span>
                    <span v-if="g.auto_approve === true" class="text-ok">· auto</span>
                    <span v-else-if="g.auto_approve === false" class="text-warn">· review</span>
                  </span>
                </div>
              </div>

              <div class="flex flex-wrap items-center gap-3 pt-1 text-xs text-muted font-mono">
                <span class="inline-flex items-center gap-1">
                  <Film class="h-3.5 w-3.5" />
                  Movies: {{ formatQuotaSummary(role.quota.movie_limit, role.quota.movie_window_days) }}
                </span>
                <span class="inline-flex items-center gap-1">
                  <Tv class="h-3.5 w-3.5" />
                  TV: {{ formatQuotaSummary(role.quota.tv_limit, role.quota.tv_window_days) }}
                </span>
              </div>
            </template>
          </div>
        </article>
      </div>
    </section>

    <!-- Tab 3: User Overrides -->
    <section v-else class="space-y-3">
      <div class="flex flex-col sm:flex-row sm:items-center justify-between gap-2">
        <p class="text-xs text-muted">
          Override profile grants (e.g., grant 4K to a specific user or deny a role default) and
          customize rolling quotas per user.
        </p>
        <input
          v-model="userSearch"
          type="search"
          aria-label="Filter users"
          placeholder="Filter users…"
          class="field w-full sm:w-56 text-base sm:text-sm"
        />
      </div>

      <div class="divide-y divide-border rounded-ui border border-border bg-card">
        <div
          v-for="u in filteredUsers"
          :key="String(u.user_id)"
          class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2.5"
        >
          <div class="min-w-0 space-y-1">
            <div class="flex flex-wrap items-center gap-2">
              <Users class="h-3.5 w-3.5 text-accent shrink-0" />
              <span class="text-sm font-semibold text-fg">{{ u.username }}</span>
              <span
                v-for="r in u.roles"
                :key="r"
                class="rounded-chip border border-border bg-bg px-1.5 py-0.5 font-mono text-[10px] text-muted"
              >
                {{ r }}
              </span>
            </div>
            <div class="flex flex-wrap items-center gap-2 text-xs text-muted font-mono">
              <span>Overrides: {{ u.profile_overrides.length }}</span>
              <span>· Movies: {{ formatQuotaSummary(u.quota_override.movie_limit, u.quota_override.movie_window_days) }}</span>
              <span>· TV: {{ formatQuotaSummary(u.quota_override.tv_limit, u.quota_override.tv_window_days) }}</span>
            </div>
          </div>
          <button type="button" class="btn btn-sm shrink-0 self-start sm:self-center" @click="openUserEditor(u)">
            <Pencil class="h-3 w-3" />
            <span>Edit Overrides</span>
          </button>
        </div>
      </div>
    </section>

    <!-- Role Policy Editor Modal -->
    <ArchitecturalModal
      :open="editingRole !== null"
      :title="`Role Request Policy · ${editingRole?.role_name ?? ''}`"
      size="lg"
      :busy="savingRole"
      @close="editingRole = null"
    >
      <div class="space-y-4">
        <div
          v-if="roleModalError"
          class="rounded-ui border border-err/40 bg-err-soft px-3 py-2 text-xs text-err"
        >
          {{ roleModalError }}
        </div>

        <div
          v-for="section in [
            { label: 'Movie Quality Profiles', list: movieProfiles, map: roleDraft.movieGrants },
            { label: 'Series Quality Profiles', list: seriesProfiles, map: roleDraft.seriesGrants },
            { label: 'Anime Quality Profiles', list: animeProfiles, map: roleDraft.animeGrants },
          ]"
          :key="section.label"
          class="space-y-2"
        >
          <div class="micro-label">{{ section.label }}</div>
          <div v-if="section.list.length === 0" class="text-xs text-muted">
            No matching quality profiles configured yet.
          </div>
          <div v-else class="space-y-1.5">
            <div
              v-for="prof in section.list"
              :key="String(prof.id)"
              class="flex flex-col sm:flex-row sm:items-center justify-between gap-2 rounded-ui border border-border bg-bg px-3 py-2"
            >
              <span class="text-xs font-medium text-fg">{{ prof.name }}</span>
              <select
                v-model="section.map[String(prof.id)]"
                :aria-label="`${section.label} ${prof.name}`"
                class="field sm:w-48 text-base sm:text-xs"
              >
                <option value="none">Not allowed</option>
                <option value="manual">Allowed · Manual approval</option>
                <option value="auto">Allowed · Auto-approve</option>
                <option value="inherit">Allowed · Inherit permission</option>
              </select>
            </div>
          </div>
        </div>

        <div class="pt-2 border-t border-border space-y-2">
          <div class="micro-label">ROLE QUOTA OVERRIDE (BLANK = INHERIT GLOBAL, 0 = UNLIMITED)</div>
          <div class="grid grid-cols-2 sm:grid-cols-4 gap-2.5">
            <div class="space-y-1">
              <label class="text-[11px] text-muted">Movie Cap</label>
              <input v-model="roleDraft.movie_limit" type="number" min="0" placeholder="Inherit" class="field text-base sm:text-sm" />
            </div>
            <div class="space-y-1">
              <label class="text-[11px] text-muted">Movie Days</label>
              <input v-model="roleDraft.movie_window_days" type="number" min="1" max="365" placeholder="Inherit" class="field text-base sm:text-sm" />
            </div>
            <div class="space-y-1">
              <label class="text-[11px] text-muted">TV Cap</label>
              <input v-model="roleDraft.tv_limit" type="number" min="0" placeholder="Inherit" class="field text-base sm:text-sm" />
            </div>
            <div class="space-y-1">
              <label class="text-[11px] text-muted">TV Days</label>
              <input v-model="roleDraft.tv_window_days" type="number" min="1" max="365" placeholder="Inherit" class="field text-base sm:text-sm" />
            </div>
          </div>
        </div>
      </div>

      <template #footer>
        <div class="flex justify-end gap-2">
          <button type="button" class="btn" :disabled="savingRole" @click="editingRole = null">
            Cancel
          </button>
          <button type="button" class="btn btn-primary" :disabled="savingRole" @click="saveRolePolicy">
            <Loader2 v-if="savingRole" class="h-3.5 w-3.5 animate-spin" />
            <span>Save Policy</span>
          </button>
        </div>
      </template>
    </ArchitecturalModal>

    <!-- User Override Editor Modal -->
    <ArchitecturalModal
      :open="editingUser !== null"
      :title="`User Request Overrides · ${editingUser?.username ?? ''}`"
      size="lg"
      :busy="savingUser"
      @close="editingUser = null"
    >
      <div class="space-y-4">
        <div
          v-if="userModalError"
          class="rounded-ui border border-err/40 bg-err-soft px-3 py-2 text-xs text-err"
        >
          {{ userModalError }}
        </div>

        <div
          v-for="section in [
            { label: 'Movie Profile Overrides', list: movieProfiles, map: userDraft.movieOverrides },
            { label: 'Series Profile Overrides', list: seriesProfiles, map: userDraft.seriesOverrides },
            { label: 'Anime Profile Overrides', list: animeProfiles, map: userDraft.animeOverrides },
          ]"
          :key="section.label"
          class="space-y-2"
        >
          <div class="micro-label">{{ section.label }}</div>
          <div v-if="section.list.length === 0" class="text-xs text-muted">
            No matching quality profiles configured yet.
          </div>
          <div v-else class="space-y-1.5">
            <div
              v-for="prof in section.list"
              :key="String(prof.id)"
              class="flex flex-col sm:flex-row sm:items-center justify-between gap-2 rounded-ui border border-border bg-bg px-3 py-2"
            >
              <span class="text-xs font-medium text-fg">{{ prof.name }}</span>
              <select
                v-model="section.map[String(prof.id)]"
                :aria-label="`${section.label} ${prof.name}`"
                class="field sm:w-52 text-base sm:text-xs"
              >
                <option value="inherit">Inherit from roles</option>
                <option value="grant_manual">Grant · Manual approval</option>
                <option value="grant_auto">Grant · Auto-approve</option>
                <option value="grant_inherit">Grant · Inherit auto-approve</option>
                <option value="deny">Deny</option>
              </select>
            </div>
          </div>
        </div>

        <div class="pt-2 border-t border-border space-y-2">
          <div class="micro-label">USER QUOTA OVERRIDE (BLANK = INHERIT, 0 = UNLIMITED)</div>
          <div class="grid grid-cols-2 sm:grid-cols-4 gap-2.5">
            <div class="space-y-1">
              <label class="text-[11px] text-muted">Movie Cap</label>
              <input v-model="userDraft.movie_limit" type="number" min="0" placeholder="Inherit" class="field text-base sm:text-sm" />
            </div>
            <div class="space-y-1">
              <label class="text-[11px] text-muted">Movie Days</label>
              <input v-model="userDraft.movie_window_days" type="number" min="1" max="365" placeholder="Inherit" class="field text-base sm:text-sm" />
            </div>
            <div class="space-y-1">
              <label class="text-[11px] text-muted">TV Cap</label>
              <input v-model="userDraft.tv_limit" type="number" min="0" placeholder="Inherit" class="field text-base sm:text-sm" />
            </div>
            <div class="space-y-1">
              <label class="text-[11px] text-muted">TV Days</label>
              <input v-model="userDraft.tv_window_days" type="number" min="1" max="365" placeholder="Inherit" class="field text-base sm:text-sm" />
            </div>
          </div>
        </div>

        <div class="pt-2 border-t border-border grid grid-cols-1 sm:grid-cols-2 gap-2.5">
          <label class="flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="userDraft.plex_auto_request_movies" type="checkbox" class="h-4 w-4 accent-accent" />
            <span>Auto-request Plex Watchlist movies</span>
          </label>
          <label class="flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="userDraft.plex_auto_request_tv" type="checkbox" class="h-4 w-4 accent-accent" />
            <span>Auto-request Plex Watchlist TV shows</span>
          </label>
        </div>
      </div>

      <template #footer>
        <div class="flex justify-end gap-2">
          <button type="button" class="btn" :disabled="savingUser" @click="editingUser = null">
            Cancel
          </button>
          <button type="button" class="btn btn-primary" :disabled="savingUser" @click="saveUserPolicy">
            <Loader2 v-if="savingUser" class="h-3.5 w-3.5 animate-spin" />
            <span>Save Overrides</span>
          </button>
        </div>
      </template>
    </ArchitecturalModal>
  </div>
</template>
