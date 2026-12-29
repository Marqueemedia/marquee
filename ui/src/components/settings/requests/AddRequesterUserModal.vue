<script setup lang="ts">
/**
 * Modal for creating a local requester account with initial role, quality-profile grants,
 * and rolling quotas. Preserves retry state cleanly on partial failure.
 */
import { computed, reactive, ref, watch } from 'vue';
import { Loader2 } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import ProfileGrantsPicker from './ProfileGrantsPicker.vue';
import QuotaLimitEditor from './QuotaLimitEditor.vue';
import { createUser } from '@/api/iam';
import type { QualityProfileResponse } from '@/api/quality';
import {
  putUserRequestPolicy,
  type RoleRequestPolicyResponse,
  type TvQuotaMode,
  type UserProfileGrantOverrideSpec,
} from '@/api/requests';
import { errorMessage } from '@/lib/api';
import { parseOptionalInt } from './policyHelpers';

const props = defineProps<{
  open: boolean;
  profiles: QualityProfileResponse[];
  requesterRolePolicies: RoleRequestPolicyResponse[];
  rolePolicyById: Map<string, RoleRequestPolicyResponse>;
  tvQuotaMode: TvQuotaMode;
}>();

const emit = defineEmits<{
  close: [];
  created: [message: string];
  'partial-error': [message: string];
}>();

const saving = ref(false);
const modalError = ref('');
const draft = reactive({
  username: '',
  email: '',
  password: '',
  roleId: '',
  profileOverrides: [] as UserProfileGrantOverrideSpec[],
  movie_limit: '' as string | number,
  movie_window_days: '' as string | number,
  tv_limit: '' as string | number,
  tv_window_days: '' as string | number,
  plex_auto_request_movies: false,
  plex_auto_request_tv: false,
});

const selectedRole = computed(
  () => props.rolePolicyById.get(draft.roleId) ?? props.requesterRolePolicies[0] ?? null,
);

watch(
  () => props.open,
  (isOpen) => {
    if (!isOpen) return;
    modalError.value = '';
    draft.username = '';
    draft.email = '';
    draft.password = '';
    const reqRole =
      props.requesterRolePolicies.find((r) => r.role_name === 'Requester') ??
      props.requesterRolePolicies[0];
    draft.roleId = reqRole ? String(reqRole.role_id) : '';
    draft.profileOverrides = [];
    draft.movie_limit = '';
    draft.movie_window_days = '';
    draft.tv_limit = '';
    draft.tv_window_days = '';
    draft.plex_auto_request_movies = false;
    draft.plex_auto_request_tv = false;
  },
);

async function saveNewUser(): Promise<void> {
  if (saving.value) return;
  saving.value = true;
  modalError.value = '';
  try {
    const created = await createUser({
      username: draft.username.trim(),
      email: draft.email.trim() || null,
      password: draft.password,
      role_ids: draft.roleId ? [draft.roleId] : [],
    });

    const hasPolicy =
      draft.profileOverrides.length > 0 ||
      String(draft.movie_limit ?? '').trim() !== '' ||
      String(draft.movie_window_days ?? '').trim() !== '' ||
      String(draft.tv_limit ?? '').trim() !== '' ||
      String(draft.tv_window_days ?? '').trim() !== '' ||
      draft.plex_auto_request_movies ||
      draft.plex_auto_request_tv;

    if (hasPolicy) {
      const movieLimit = parseOptionalInt(draft.movie_limit);
      const tvLimit = parseOptionalInt(draft.tv_limit);
      try {
        await putUserRequestPolicy(String(created.id), {
          profile_overrides: draft.profileOverrides,
          quota_override: {
            movie_limit: movieLimit,
            movie_window_days:
              movieLimit === null ? null : parseOptionalInt(draft.movie_window_days),
            tv_limit: tvLimit,
            tv_window_days: tvLimit === null ? null : parseOptionalInt(draft.tv_window_days),
          },
          plex_auto_request_movies: draft.plex_auto_request_movies,
          plex_auto_request_tv: draft.plex_auto_request_tv,
        });
      } catch (policyErr) {
        // User already exists in IAM — close modal and refresh roster so admin can edit their policy
        // instead of getting stuck with a duplicate-username error on retry.
        emit(
          'partial-error',
          `Created user "${created.username}", but failed to apply request policy: ${errorMessage(policyErr, 'Unknown error')}`,
        );
        return;
      }
    }

    emit('created', `Created user "${created.username}".`);
    emit('close');
  } catch (err) {
    modalError.value = errorMessage(err, 'Failed to create user.');
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    title="Add Requester User"
    size="lg"
    :busy="saving"
    @close="emit('close')"
  >
    <form id="add-requester-user-form" class="space-y-4" @submit.prevent="saveNewUser">
      <div
        v-if="modalError"
        role="alert"
        class="rounded-ui border border-err/40 bg-err-soft px-3 py-2 text-xs text-err"
      >
        {{ modalError }}
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <div class="space-y-1">
          <label class="text-xs font-medium text-fg">Username</label>
          <input
            v-model="draft.username" aria-label="Username"
            type="text"
            required
            minlength="2"
            maxlength="64"
            class="field w-full text-base sm:text-sm"
            placeholder="e.g. sarah"
          />
        </div>
        <div class="space-y-1">
          <label class="text-xs font-medium text-fg">Email <span class="text-muted font-normal">(optional)</span></label>
          <input
            v-model="draft.email" aria-label="Email address"
            type="email"
            class="field w-full text-base sm:text-sm"
            placeholder="sarah@example.com"
          />
        </div>
        <div class="space-y-1">
          <label class="text-xs font-medium text-fg">Password</label>
          <input
            v-model="draft.password" aria-label="Password"
            type="password"
            required
            minlength="8"
            autocomplete="new-password"
            class="field w-full text-base sm:text-sm"
            placeholder="At least 8 characters"
          />
        </div>
        <div class="space-y-1">
          <label class="text-xs font-medium text-fg">Requester Role</label>
          <select
            v-if="requesterRolePolicies.length > 1"
            v-model="draft.roleId" aria-label="Requester role"
            class="field w-full text-base sm:text-sm"
          >
            <option v-for="r in requesterRolePolicies" :key="String(r.role_id)" :value="String(r.role_id)">
              {{ r.role_name }}
            </option>
          </select>
          <div
            v-else
            class="field w-full text-base sm:text-sm bg-obi text-fg flex items-center"
          >
            {{ selectedRole?.role_name ?? 'Requester' }}
          </div>
        </div>
      </div>

      <div class="space-y-1.5 pt-2 border-t border-border">
        <label class="text-xs font-medium text-fg">Allowed Request Profiles</label>
        <ProfileGrantsPicker
          mode="user"
          :profiles="profiles"
          :inherited-grants="selectedRole?.profile_grants ?? []"
          :user-overrides="draft.profileOverrides"
          :role-label="selectedRole?.role_name ?? 'Requester'"
          @update:user-overrides="draft.profileOverrides = $event"
        />
      </div>

      <div class="space-y-2 pt-2 border-t border-border">
        <div class="micro-label">REQUEST LIMITS</div>
        <QuotaLimitEditor
          v-model:movie-limit="draft.movie_limit"
          v-model:movie-window-days="draft.movie_window_days"
          v-model:tv-limit="draft.tv_limit"
          v-model:tv-window-days="draft.tv_window_days"
          :tv-quota-mode="tvQuotaMode"
          inherit-label="Uses role / global default"
        />
      </div>
    </form>

    <template #footer>
      <div class="flex justify-end gap-2">
        <button type="button" class="btn" :disabled="saving" @click="emit('close')">
          Cancel
        </button>
        <button
          type="submit"
          form="add-requester-user-form"
          class="btn btn-primary"
          :disabled="saving"
        >
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          <span>Create User</span>
        </button>
      </div>
    </template>
  </ArchitecturalModal>
</template>
