<script setup lang="ts">
/**
 * Modal for editing per-user request policy overrides (custom quotas, Plex auto-request
 * flags, and profile grant allow/deny overrides) over inherited role defaults.
 */
import { computed, reactive, ref, watch } from 'vue';
import { RouterLink } from 'vue-router';
import { Loader2 } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import ProfileGrantsPicker from './ProfileGrantsPicker.vue';
import QuotaLimitEditor from './QuotaLimitEditor.vue';
import type { QualityProfileResponse } from '@/api/quality';
import {
  putUserRequestPolicy,
  type RoleProfileGrantSpec,
  type RoleRequestPolicyResponse,
  type TvQuotaMode,
  type UserProfileGrantOverrideSpec,
  type UserRequestPolicyResponse,
} from '@/api/requests';
import { errorMessage } from '@/lib/api';
import { mergeRoleGrants, parseOptionalInt } from './policyHelpers';

const props = defineProps<{
  user: UserRequestPolicyResponse | null;
  profiles: QualityProfileResponse[];
  rolePolicyById: Map<string, RoleRequestPolicyResponse>;
  tvQuotaMode: TvQuotaMode;
}>();

const emit = defineEmits<{
  close: [];
  saved: [username: string];
}>();

const saving = ref(false);
const modalError = ref('');
const draft = reactive({
  profileOverrides: [] as UserProfileGrantOverrideSpec[],
  movie_limit: '' as string | number,
  movie_window_days: '' as string | number,
  tv_limit: '' as string | number,
  tv_window_days: '' as string | number,
  plex_auto_request_movies: false,
  plex_auto_request_tv: false,
});

const inheritedGrants = computed<RoleProfileGrantSpec[]>(() => {
  if (!props.user) return [];
  return mergeRoleGrants(props.user.role_ids.map(String), props.rolePolicyById);
});

const roleLabel = computed(() => {
  if (!props.user) return 'Role';
  return props.user.roles.join(' / ') || 'Role';
});

watch(
  () => props.user,
  (u) => {
    if (!u) return;
    modalError.value = '';
    draft.profileOverrides = u.profile_overrides.map((ov) => ({ ...ov }));
    draft.movie_limit =
      u.quota_override.movie_limit != null ? String(u.quota_override.movie_limit) : '';
    draft.movie_window_days =
      u.quota_override.movie_window_days != null ? String(u.quota_override.movie_window_days) : '';
    draft.tv_limit = u.quota_override.tv_limit != null ? String(u.quota_override.tv_limit) : '';
    draft.tv_window_days =
      u.quota_override.tv_window_days != null ? String(u.quota_override.tv_window_days) : '';
    draft.plex_auto_request_movies = u.plex_auto_request_movies;
    draft.plex_auto_request_tv = u.plex_auto_request_tv;
  },
  { immediate: true },
);

async function saveUserPolicy(): Promise<void> {
  if (!props.user || saving.value) return;
  saving.value = true;
  modalError.value = '';
  const movieLimit = parseOptionalInt(draft.movie_limit);
  const tvLimit = parseOptionalInt(draft.tv_limit);
  try {
    await putUserRequestPolicy(String(props.user.user_id), {
      profile_overrides: draft.profileOverrides,
      quota_override: {
        movie_limit: movieLimit,
        movie_window_days: movieLimit === null ? null : parseOptionalInt(draft.movie_window_days),
        tv_limit: tvLimit,
        tv_window_days: tvLimit === null ? null : parseOptionalInt(draft.tv_window_days),
      },
      plex_auto_request_movies: draft.plex_auto_request_movies,
      plex_auto_request_tv: draft.plex_auto_request_tv,
    });
    emit('saved', props.user.username);
    emit('close');
  } catch (err) {
    modalError.value = errorMessage(err, 'Failed to save user request access.');
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="user !== null"
    :title="`Edit Request Access · ${user?.username ?? ''}`"
    size="lg"
    :busy="saving"
    @close="emit('close')"
  >
    <div class="space-y-4">
      <div
        v-if="modalError"
        role="alert"
        class="rounded-ui border border-err/40 bg-err-soft px-3 py-2 text-xs text-err"
      >
        {{ modalError }}
      </div>

      <!-- Read-only Role Display (role changes belong in Settings -> IAM) -->
      <div class="flex flex-wrap items-center justify-between gap-2 rounded-ui border border-border bg-bg px-3 py-2 text-xs">
        <div class="flex flex-wrap items-center gap-1.5">
          <span class="text-muted">Role:</span>
          <span
            v-for="r in user?.roles ?? []"
            :key="r"
            class="rounded-chip border border-accent/30 bg-accent-soft px-2 py-0.5 font-mono text-[11px] font-medium text-accent"
          >
            {{ r }}
          </span>
        </div>
        <RouterLink
          to="/settings/users?tab=roles"
          class="text-[11px] text-accent hover:underline shrink-0"
        >
          Manage roles →
        </RouterLink>
      </div>

      <!-- Allowed Profiles Multi-Select Dropdown -->
      <div class="space-y-1.5 pt-2 border-t border-border">
        <label class="text-xs font-medium text-fg">Allowed Request Profiles</label>
        <ProfileGrantsPicker
          mode="user"
          :profiles="profiles"
          :inherited-grants="inheritedGrants"
          :user-overrides="draft.profileOverrides"
          :role-label="roleLabel"
          placeholder="Tick profiles this user can request…"
          @update:user-overrides="draft.profileOverrides = $event"
        />
      </div>

      <!-- Quotas -->
      <div class="pt-2 border-t border-border space-y-2">
        <div class="micro-label">REQUEST LIMITS</div>
        <QuotaLimitEditor
          v-model:movie-limit="draft.movie_limit"
          v-model:movie-window-days="draft.movie_window_days"
          v-model:tv-limit="draft.tv_limit"
          v-model:tv-window-days="draft.tv_window_days"
          :tv-quota-mode="tvQuotaMode"
          :inherit-label="`Uses ${roleLabel} / global default`"
        />
      </div>

      <!-- Plex Watchlist Auto-Request -->
      <div class="pt-2 border-t border-border space-y-2">
        <div class="micro-label">PLEX WATCHLIST AUTO-REQUEST</div>
        <div class="flex flex-wrap gap-4">
          <label class="flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="draft.plex_auto_request_movies" type="checkbox" class="h-4 w-4 accent-accent" />
            <span>Auto-request Watchlisted Movies</span>
          </label>
          <label class="flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="draft.plex_auto_request_tv" type="checkbox" class="h-4 w-4 accent-accent" />
            <span>Auto-request Watchlisted TV</span>
          </label>
        </div>
      </div>
    </div>

    <template #footer>
      <div class="flex justify-end gap-2">
        <button type="button" class="btn" :disabled="saving" @click="emit('close')">
          Cancel
        </button>
        <button type="button" class="btn btn-primary" :disabled="saving" @click="saveUserPolicy">
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          <span>Save Access</span>
        </button>
      </div>
    </template>
  </ArchitecturalModal>
</template>
