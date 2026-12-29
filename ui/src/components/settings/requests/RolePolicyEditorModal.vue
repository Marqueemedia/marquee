<script setup lang="ts">
/**
 * Modal for editing a role's default request profile grants, auto-approve flags,
 * and rolling 7-day movie/TV request quotas.
 */
import { reactive, ref, watch } from 'vue';
import { Loader2 } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import ProfileGrantsPicker from './ProfileGrantsPicker.vue';
import QuotaLimitEditor from './QuotaLimitEditor.vue';
import type { QualityProfileResponse } from '@/api/quality';
import {
  putRoleRequestPolicy,
  type RoleProfileGrantSpec,
  type RoleRequestPolicyResponse,
  type TvQuotaMode,
} from '@/api/requests';
import { errorMessage } from '@/lib/api';
import { parseOptionalInt } from './policyHelpers';

const props = defineProps<{
  role: RoleRequestPolicyResponse | null;
  profiles: QualityProfileResponse[];
  tvQuotaMode: TvQuotaMode;
}>();

const emit = defineEmits<{
  close: [];
  saved: [roleName: string];
}>();

const saving = ref(false);
const modalError = ref('');
const draft = reactive({
  grants: [] as RoleProfileGrantSpec[],
  movie_limit: '' as string | number,
  movie_window_days: '' as string | number,
  tv_limit: '' as string | number,
  tv_window_days: '' as string | number,
});

watch(
  () => props.role,
  (rp) => {
    if (!rp) return;
    modalError.value = '';
    draft.grants = rp.profile_grants.map((g) => ({ ...g }));
    draft.movie_limit = rp.quota.movie_limit != null ? String(rp.quota.movie_limit) : '';
    draft.movie_window_days =
      rp.quota.movie_window_days != null ? String(rp.quota.movie_window_days) : '';
    draft.tv_limit = rp.quota.tv_limit != null ? String(rp.quota.tv_limit) : '';
    draft.tv_window_days = rp.quota.tv_window_days != null ? String(rp.quota.tv_window_days) : '';
  },
  { immediate: true },
);

async function saveRolePolicy(): Promise<void> {
  if (!props.role || saving.value) return;
  saving.value = true;
  modalError.value = '';
  const movieLimit = parseOptionalInt(draft.movie_limit);
  const tvLimit = parseOptionalInt(draft.tv_limit);
  try {
    await putRoleRequestPolicy(String(props.role.role_id), {
      profile_grants: draft.grants,
      quota: {
        movie_limit: movieLimit,
        movie_window_days: movieLimit === null ? null : parseOptionalInt(draft.movie_window_days),
        tv_limit: tvLimit,
        tv_window_days: tvLimit === null ? null : parseOptionalInt(draft.tv_window_days),
      },
    });
    emit('saved', props.role.role_name);
    emit('close');
  } catch (err) {
    modalError.value = errorMessage(err, 'Failed to save role policy.');
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="role !== null"
    :title="`Role Request Policy · ${role?.role_name ?? ''}`"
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

      <div class="space-y-1.5">
        <label class="text-xs font-medium text-fg">Allowed Request Profiles</label>
        <ProfileGrantsPicker
          mode="role"
          :profiles="profiles"
          :role-grants="draft.grants"
          placeholder="Tick profiles this role can request…"
          @update:role-grants="draft.grants = $event"
        />
      </div>

      <div class="pt-2 border-t border-border space-y-2">
        <div class="micro-label">ROLE REQUEST LIMITS</div>
        <QuotaLimitEditor
          v-model:movie-limit="draft.movie_limit"
          v-model:movie-window-days="draft.movie_window_days"
          v-model:tv-limit="draft.tv_limit"
          v-model:tv-window-days="draft.tv_window_days"
          :tv-quota-mode="tvQuotaMode"
          inherit-label="Uses global default"
        />
      </div>
    </div>

    <template #footer>
      <div class="flex justify-end gap-2">
        <button type="button" class="btn" :disabled="saving" @click="emit('close')">
          Cancel
        </button>
        <button type="button" class="btn btn-primary" :disabled="saving" @click="saveRolePolicy">
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          <span>Save Policy</span>
        </button>
      </div>
    </template>
  </ArchitecturalModal>
</template>
