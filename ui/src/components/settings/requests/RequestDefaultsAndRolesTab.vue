<script setup lang="ts">
/**
 * Requests Settings tab presenting global request toggles/defaults and role-level
 * profile grant & quota policy cards. Respects `canWrite` permission gating.
 */
import { computed } from 'vue';
import { Loader2, Pencil, Save, Sliders, Zap } from 'lucide-vue-next';
import QuotaLimitEditor from './QuotaLimitEditor.vue';
import type { RoleRequestPolicyResponse, TvQuotaMode } from '@/api/requests';
import { formatQuotaSummary, summarizeRoleGrants } from './policyHelpers';

export interface GeneralRequestDefaultsForm {
  enabled: boolean;
  movie_limit: number;
  movie_window_days: number;
  tv_limit: number;
  tv_window_days: number;
  tv_quota_mode: TvQuotaMode;
  allow_requester_note: boolean;
  auto_search_on_approve: boolean;
  plex_watchlist_sync_enabled: boolean;
  plex_watchlist_sync_interval_secs: number;
}

const props = defineProps<{
  form: GeneralRequestDefaultsForm;
  requesterRolePolicies: RoleRequestPolicyResponse[];
  profileNameMap: Map<string, string>;
  savingGeneral: boolean;
  canEditSettings: boolean;
  canWritePolicies: boolean;
  showRoleCards?: boolean;
}>();

const emit = defineEmits<{
  'save-general': [];
  'edit-role': [role: RoleRequestPolicyResponse];
}>();

const plexSyncIntervalMinutes = computed({
  get: () =>
    Math.max(5, Math.round((Number(props.form.plex_watchlist_sync_interval_secs) || 1800) / 60)),
  set: (mins: number) => {
    const clamped = Math.max(5, Math.min(1440, Math.trunc(Number(mins) || 30)));
    props.form.plex_watchlist_sync_interval_secs = clamped * 60;
  },
});
</script>

<template>
  <div class="space-y-5">
    <form
      class="space-y-4 rounded-ui border border-border bg-card p-4 sm:p-5"
      @submit.prevent="emit('save-general')"
    >
      <div class="flex items-center gap-2 border-b border-border pb-2.5">
        <Sliders class="h-4 w-4 text-accent" />
        <h3 class="text-sm font-semibold text-fg">Global Request Defaults</h3>
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3.5">
        <label class="flex items-start gap-2.5 rounded-ui border border-border bg-bg p-3 cursor-pointer">
          <input
            v-model="form.enabled"
            type="checkbox"
            :disabled="!canEditSettings"
            class="mt-0.5 h-4 w-4 accent-accent shrink-0"
          />
          <div>
            <div class="text-xs font-semibold text-fg">Enable Media Requests</div>
            <p class="text-[11px] text-muted">Allow users with request access to submit new movie &amp; TV requests.</p>
          </div>
        </label>

        <label class="flex items-start gap-2.5 rounded-ui border border-border bg-bg p-3 cursor-pointer">
          <input
            v-model="form.auto_search_on_approve"
            type="checkbox"
            :disabled="!canEditSettings"
            class="mt-0.5 h-4 w-4 accent-accent shrink-0"
          />
          <div>
            <div class="text-xs font-semibold text-fg">Auto-Search on Approval</div>
            <p class="text-[11px] text-muted">Automatically enqueue an indexer search when a request is approved.</p>
          </div>
        </label>

        <label class="flex items-start gap-2.5 rounded-ui border border-border bg-bg p-3 cursor-pointer">
          <input
            v-model="form.allow_requester_note"
            type="checkbox"
            :disabled="!canEditSettings"
            class="mt-0.5 h-4 w-4 accent-accent shrink-0"
          />
          <div>
            <div class="text-xs font-semibold text-fg">Allow Requester Notes</div>
            <p class="text-[11px] text-muted">Let requesters attach an optional note when submitting requests.</p>
          </div>
        </label>

        <label class="flex items-start gap-2.5 rounded-ui border border-border bg-bg p-3 cursor-pointer">
          <input
            v-model="form.plex_watchlist_sync_enabled"
            type="checkbox"
            :disabled="!canEditSettings"
            class="mt-0.5 h-4 w-4 accent-accent shrink-0"
          />
          <div>
            <div class="text-xs font-semibold text-fg">Background Plex Watchlist Sync</div>
            <p class="text-[11px] text-muted">Periodically sync Plex Discover Watchlists for linked users.</p>
          </div>
        </label>
      </div>

      <div class="space-y-3 pt-2 border-t border-border">
        <div class="space-y-0.5">
          <div class="micro-label">DEFAULT REQUEST LIMITS</div>
          <p class="text-[11px] text-muted">
            Rolling limits control how many requests a user can submit within a sliding window of days.
          </p>
        </div>

        <QuotaLimitEditor
          v-model:movie-limit="form.movie_limit"
          v-model:movie-window-days="form.movie_window_days"
          v-model:tv-limit="form.tv_limit"
          v-model:tv-window-days="form.tv_window_days"
          :tv-quota-mode="form.tv_quota_mode"
          :allow-inherit="false"
          :disabled="!canEditSettings"
        />

        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3.5 pt-1">
          <div class="space-y-1">
            <label for="req-tv-mode" class="text-xs font-medium text-fg">How TV Limits Are Counted</label>
            <select
              id="req-tv-mode"
              v-model="form.tv_quota_mode"
              :disabled="!canEditSettings"
              class="field w-full text-base sm:text-sm"
            >
              <option value="series">1 slot per TV show requested</option>
              <option value="season">1 slot per individual season requested</option>
            </select>
          </div>
          <div class="space-y-1">
            <label for="req-plex-interval" class="text-xs font-medium text-fg">
              Plex Watchlist Sync Frequency <span class="text-muted">(minutes)</span>
            </label>
            <input
              id="req-plex-interval"
              v-model.number="plexSyncIntervalMinutes"
              type="number"
              min="5"
              max="1440"
              :disabled="!canEditSettings"
              class="field w-full text-base sm:text-sm"
            />
          </div>
        </div>
      </div>

      <div class="flex justify-end pt-2 border-t border-border">
        <button
          type="submit"
          class="btn btn-primary"
          :disabled="savingGeneral || !canEditSettings"
        >
          <Loader2 v-if="savingGeneral" class="h-3.5 w-3.5 animate-spin" />
          <Save v-else class="h-3.5 w-3.5" />
          <span>Save Defaults</span>
        </button>
      </div>
    </form>

    <!-- Requester Role Policy Templates -->
    <section v-if="showRoleCards !== false" class="space-y-2.5">
      <div class="micro-label">REQUESTER ROLE TEMPLATES</div>
      <div class="grid grid-cols-1 md:grid-cols-2 gap-3">
        <div
          v-for="rp in requesterRolePolicies"
          :key="String(rp.role_id)"
          class="rounded-ui border border-border bg-card p-4 space-y-2.5"
        >
          <div class="flex items-start justify-between gap-2">
            <div>
              <div class="flex items-center gap-2">
                <h4 class="text-sm font-semibold text-fg">{{ rp.role_name }}</h4>
                <span
                  v-if="rp.is_system"
                  class="rounded-chip border border-border bg-bg px-1.5 py-0.5 font-mono text-[10px] text-muted"
                >
                  System
                </span>
              </div>
              <p class="mt-0.5 text-[11px] font-mono text-muted">
                Movies: {{ formatQuotaSummary(rp.quota.movie_limit, rp.quota.movie_window_days) }}
                · TV: {{ formatQuotaSummary(rp.quota.tv_limit, rp.quota.tv_window_days) }}
              </p>
            </div>
            <button
              v-if="canWritePolicies"
              type="button"
              class="btn btn-sm shrink-0"
              @click="emit('edit-role', rp)"
            >
              <Pencil class="h-3 w-3" />
              <span>Edit Policy</span>
            </button>
          </div>

          <div class="flex flex-wrap gap-1 pt-2 border-t border-border">
            <span
              v-if="rp.role_name === 'Admin'"
              class="rounded-chip border border-ok/30 bg-ok-soft px-1.5 py-0.5 font-mono text-[10px] text-ok"
            >
              All Quality Profiles (Auto-Approve)
            </span>
            <template v-else-if="rp.profile_grants.length > 0">
              <span
                v-for="g in summarizeRoleGrants(rp.profile_grants, profileNameMap)"
                :key="g.key"
                class="inline-flex items-center gap-1 rounded-chip border px-1.5 py-0.5 font-mono text-[10px]"
                :class="g.auto ? 'border-ok/40 bg-ok-soft text-ok' : 'border-border bg-bg text-fg'"
              >
                <span>{{ g.label }}</span>
                <Zap v-if="g.auto" class="h-2.5 w-2.5 shrink-0" />
              </span>
            </template>
            <span v-else class="font-mono text-[11px] text-muted">
              No quality profiles granted
            </span>
          </div>
        </div>
      </div>
    </section>
  </div>
</template>
