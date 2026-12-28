<script setup lang="ts">
/**
 * Modal for creating, copying, emailing, and revoking shareable Marquee invite links
 * (local and/or Plex signup) with role/profile/quota snapshots.
 * Requires interactive session with `users.invite` (or `system.users`); probes `/api/v1/invites/email-status`
 * to gate optional SMTP invite email dispatch.
 */
import { computed, onUnmounted, reactive, ref, watch } from 'vue';
import {
  AlertCircle,
  Check,
  CheckCircle2,
  Copy,
  Link2,
  Loader2,
  Plus,
  Trash2,
} from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import ProfileGrantsPicker from '@/components/settings/requests/ProfileGrantsPicker.vue';
import QuotaLimitEditor from '@/components/settings/requests/QuotaLimitEditor.vue';
import { getAuthProviders } from '@/api/auth';
import type { QualityProfileResponse } from '@/api/quality';
import type { ExternalServerUserResponse } from '@/api/settings';
import {
  createInvite,
  getInviteEmailStatus,
  listInvites,
  revokeInvite,
  type RoleRequestPolicyResponse,
  type TvQuotaMode,
  type UserInviteResponse,
  type UserProfileGrantOverrideSpec,
} from '@/api/requests';
import { errorMessage, resolveBasePath } from '@/lib/api';
import { copyToClipboard } from '@/lib/clipboard';
import { useAuthStore } from '@/stores/auth';

const props = withDefaults(
  defineProps<{
    open: boolean;
    profiles: QualityProfileResponse[];
    rolePolicies: RoleRequestPolicyResponse[];
    tvQuotaMode?: TvQuotaMode;
    plexUsers?: ExternalServerUserResponse[];
    initialTargetPlexUser?: ExternalServerUserResponse | null;
  }>(),
  {
    tvQuotaMode: 'series',
    plexUsers: () => [],
    initialTargetPlexUser: null,
  },
);

const emit = defineEmits<{
  close: [];
  changed: [activeCount: number];
}>();

const auth = useAuthStore();
const isActorAdmin = computed(() => Boolean(auth.principal?.roles?.includes('Admin')));
const canWriteInvites = computed(() => auth.canWrite);

const loading = ref(false);
const creating = ref(false);
const revokingId = ref<string | null>(null);
const modalError = ref('');
const modalFeedback = ref('');
const copiedId = ref<string | null>(null);
let copyTimer: ReturnType<typeof setTimeout> | null = null;
let emailStatusSeq = 0;
let authProvidersSeq = 0;
let invitesLoadSeq = 0;
const invites = ref<UserInviteResponse[]>([]);
const plexAuthEnabled = ref(true);
const localAuthEnabled = ref(true);
const smtpConfigured = ref(false);
const publicUrlConfigured = ref(false);
const configuredPublicUrl = ref('');
const emailStatusChecked = ref(false);

const canSendInviteEmail = computed(
  () => smtpConfigured.value && publicUrlConfigured.value,
);
const inviteEmailDisabledReason = computed(() => {
  if (!emailStatusChecked.value) return 'Checking outbound email availability…';
  if (!smtpConfigured.value) {
    return 'Enable and configure Outbound Email (SMTP) in Settings → Notifications & Email to send invite emails.';
  }
  if (!publicUrlConfigured.value) {
    return 'Configure Public URL in Settings → General & Network to send invite emails.';
  }
  return undefined;
});

const draft = reactive({
  label: '',
  roleId: '',
  targetPlexId: '',
  allow_plex: true,
  allow_local: true,
  max_uses: '1',
  expires_in_hours: '168',
  profileOverrides: [] as UserProfileGrantOverrideSpec[],
  movie_limit: '' as string | number,
  movie_window_days: '' as string | number,
  tv_limit: '' as string | number,
  tv_window_days: '' as string | number,
  plex_auto_request_movies: false,
  plex_auto_request_tv: false,
  send_email: false,
  email: '',
});

const selectedTargetPlexUser = computed(
  () => props.plexUsers.find((u) => u.external_id === draft.targetPlexId) ?? null,
);

const selectedRole = computed(() =>
  props.rolePolicies.find((r) => String(r.role_id) === draft.roleId) ?? null,
);

function enforcePlexTargetMethodRules(): void {
  if (selectedTargetPlexUser.value) {
    draft.allow_plex = true;
    draft.allow_local = false;
    draft.max_uses = '1';
  }
}

function resetDraft(initialTarget: ExternalServerUserResponse | null): void {
  draft.label = initialTarget ? initialTarget.username : '';
  draft.targetPlexId = initialTarget ? initialTarget.external_id : '';
  draft.allow_plex = plexAuthEnabled.value;
  draft.allow_local = initialTarget ? false : localAuthEnabled.value;
  draft.max_uses = '1';
  draft.expires_in_hours = '168';
  draft.profileOverrides = [];
  draft.movie_limit = '';
  draft.movie_window_days = '';
  draft.tv_limit = '';
  draft.tv_window_days = '';
  draft.plex_auto_request_movies = false;
  draft.plex_auto_request_tv = false;
  draft.send_email = false;
  draft.email = initialTarget?.email ?? '';
  const hasCurrentRole = props.rolePolicies.some((r) => String(r.role_id) === draft.roleId);
  if (!hasCurrentRole) {
    const reqRole =
      props.rolePolicies.find((r) => r.role_name === 'Requester') ?? props.rolePolicies[0];
    draft.roleId = reqRole ? String(reqRole.role_id) : '';
  }
  enforcePlexTargetMethodRules();
}

function onTargetPlexChange(): void {
  const target = selectedTargetPlexUser.value;
  if (target) {
    enforcePlexTargetMethodRules();
    if (!draft.label.trim()) {
      draft.label = target.username;
    }
    if (target.email && !draft.email.trim()) {
      draft.email = target.email;
    }
  } else {
    draft.allow_plex = plexAuthEnabled.value;
    draft.allow_local = localAuthEnabled.value;
    if (
      modalError.value ===
      'Enable Plex Authentication before creating a Plex-targeted invite, or clear the Target Plex User.'
    ) {
      modalError.value = '';
    }
  }
}

function parseOptionalInt(raw: string | number | null | undefined): number | null {
  const trimmed = String(raw ?? '').trim();
  if (!trimmed) return null;
  const n = Number(trimmed);
  return Number.isFinite(n) ? Math.trunc(n) : null;
}

function inviteUrl(code: string): string {
  const origin = (configuredPublicUrl.value || window.location.origin).replace(/\/+$/, '');
  const base = resolveBasePath().replace(/\/+$/, '');
  // If PUBLIC_URL already embeds the subpath, avoid duplicating it.
  if (base && origin.endsWith(base)) {
    return `${origin}/invite/${encodeURIComponent(code)}`;
  }
  return `${origin}${base}/invite/${encodeURIComponent(code)}`;
}

async function copyInvite(inv: UserInviteResponse): Promise<void> {
  if (!inv.code) return;
  const url = inviteUrl(inv.code);
  const ok = await copyToClipboard(url);
  if (ok) {
    copiedId.value = String(inv.id);
    if (copyTimer) clearTimeout(copyTimer);
    copyTimer = setTimeout(() => {
      if (copiedId.value === String(inv.id)) copiedId.value = null;
      copyTimer = null;
    }, 2000);
  } else {
    modalError.value = `Copy failed — share this link manually: ${url}`;
  }
}

onUnmounted(() => {
  if (copyTimer) {
    clearTimeout(copyTimer);
    copyTimer = null;
  }
});

async function loadInvites(): Promise<void> {
  const seq = ++invitesLoadSeq;
  loading.value = true;
  modalError.value = '';
  try {
    const res = await listInvites();
    if (seq !== invitesLoadSeq || !props.open) return;
    invites.value = res;
    emit(
      'changed',
      invites.value.filter((i) => i.status === 'active').length,
    );
  } catch (err) {
    if (seq !== invitesLoadSeq || !props.open) return;
    modalError.value = errorMessage(err, 'Failed to load invites.');
  } finally {
    if (seq === invitesLoadSeq) {
      loading.value = false;
    }
  }
}

async function handleCreate(): Promise<void> {
  if (!canWriteInvites.value || creating.value) return;
  const target = selectedTargetPlexUser.value;
  if (target && !plexAuthEnabled.value) {
    modalError.value = 'Enable Plex Authentication before creating a Plex-targeted invite.';
    return;
  }
  const effectiveAllowPlex = target ? true : draft.allow_plex;
  const effectiveAllowLocal = target ? false : draft.allow_local;
  if (!effectiveAllowLocal && !effectiveAllowPlex) {
    modalError.value = 'Enable at least one sign-up method (Plex or Local).';
    return;
  }
  creating.value = true;
  modalError.value = '';
  modalFeedback.value = '';
  const requestedEmailSend = draft.send_email;
  const targetEmail = requestedEmailSend ? draft.email.trim() || target?.email || '' : '';
  const movieLimit = parseOptionalInt(draft.movie_limit);
  const tvLimit = parseOptionalInt(draft.tv_limit);
  try {
    const created = await createInvite({
      label: draft.label.trim() || (target ? target.username : null),
      role_id: draft.roleId || null,
      allow_local: effectiveAllowLocal,
      allow_plex: effectiveAllowPlex,
      profile_overrides: draft.profileOverrides,
      quota_override: {
        movie_limit: movieLimit,
        movie_window_days: movieLimit === null ? null : parseOptionalInt(draft.movie_window_days),
        tv_limit: tvLimit,
        tv_window_days: tvLimit === null ? null : parseOptionalInt(draft.tv_window_days),
      },
      plex_auto_request_movies: draft.plex_auto_request_movies,
      plex_auto_request_tv: draft.plex_auto_request_tv,
      max_uses: target ? 1 : parseOptionalInt(draft.max_uses),
      expires_in_hours: parseOptionalInt(draft.expires_in_hours),
      target_plex_id: target?.external_id ?? null,
      target_plex_username: target?.username ?? null,
      target_plex_email: target?.email ?? null,
      email: requestedEmailSend ? targetEmail || null : null,
      send_email: requestedEmailSend,
    });
    resetDraft(null);
    await loadInvites();
    if (requestedEmailSend && targetEmail) {
      modalFeedback.value = `Invite created and email queued for ${targetEmail}.`;
    }
    if (created.code) {
      await copyInvite(created);
    }
  } catch (err) {
    modalError.value = errorMessage(err, 'Failed to create invite link.');
  } finally {
    creating.value = false;
  }
}

async function handleRevoke(id: string): Promise<void> {
  if (!canWriteInvites.value || revokingId.value) return;
  revokingId.value = id;
  modalError.value = '';
  try {
    await revokeInvite(id);
    await loadInvites();
  } catch (err) {
    modalError.value = errorMessage(err, 'Failed to revoke invite.');
  } finally {
    revokingId.value = null;
  }
}

function statusPillClass(status: UserInviteResponse['status']): string {
  switch (status) {
    case 'active':
      return 'border-ok/40 bg-ok-soft text-ok';
    case 'used_up':
      return 'border-border bg-bg text-muted';
    case 'expired':
      return 'border-warn/40 bg-warn-soft text-warn';
    case 'revoked':
      return 'border-err/40 bg-err-soft text-err';
  }
}

watch(
  () => [props.open, props.initialTargetPlexUser] as const,
  ([isOpen, initialTarget]) => {
    if (isOpen) {
      modalError.value = '';
      modalFeedback.value = '';
      resetDraft(initialTarget ?? null);
      authProvidersSeq += 1;
      const authSeq = authProvidersSeq;
      void getAuthProviders()
        .then((p) => {
          if (authSeq !== authProvidersSeq || !props.open) return;
          plexAuthEnabled.value = p.plex_enabled;
          localAuthEnabled.value = p.local_enabled;
          if (selectedTargetPlexUser.value) {
            if (!p.plex_enabled) {
              draft.allow_plex = false;
              draft.allow_local = false;
              modalError.value =
                'Enable Plex Authentication before creating a Plex-targeted invite, or clear the Target Plex User.';
            } else {
              enforcePlexTargetMethodRules();
            }
          } else {
            if (!p.plex_enabled) draft.allow_plex = false;
            if (!p.local_enabled) draft.allow_local = false;
            if (!p.plex_enabled && p.local_enabled) draft.allow_local = true;
          }
        })
        .catch(() => {
          // non-fatal
        });
      emailStatusSeq += 1;
      const reqSeq = emailStatusSeq;
      void getInviteEmailStatus()
        .then((cfg) => {
          if (reqSeq !== emailStatusSeq || !props.open) return;
          smtpConfigured.value = cfg.smtp_configured;
          publicUrlConfigured.value = cfg.public_url_configured;
          configuredPublicUrl.value = (cfg.public_url ?? '').trim();
          emailStatusChecked.value = true;
        })
        .catch(() => {
          if (reqSeq !== emailStatusSeq || !props.open) return;
          smtpConfigured.value = false;
          publicUrlConfigured.value = false;
          configuredPublicUrl.value = '';
          emailStatusChecked.value = true;
        });
      void loadInvites();
    }
  },
);
</script>

<template>
  <ArchitecturalModal
    :open="open"
    title="Shareable Invite Links"
    size="lg"
    :busy="creating"
    @close="emit('close')"
  >
    <div class="space-y-5">
      <div
        v-if="modalFeedback"
        role="status"
        class="flex items-start gap-2 rounded-ui border border-ok/40 bg-ok-soft px-3 py-2 text-xs font-mono text-ok"
      >
        <CheckCircle2 class="h-4 w-4 shrink-0 mt-0.5" />
        <span class="min-w-0 break-words">{{ modalFeedback }}</span>
      </div>
      <div
        v-if="modalError"
        role="alert"
        class="flex items-start gap-2 rounded-ui border border-err/40 bg-err-soft px-3 py-2 text-xs text-err"
      >
        <AlertCircle class="h-4 w-4 shrink-0 mt-0.5" />
        <span class="min-w-0 break-all">{{ modalError }}</span>
      </div>

      <!-- Create Invite Form -->
      <form
        v-if="canWriteInvites"
        class="rounded-ui border border-border bg-bg p-3.5 space-y-3"
        @submit.prevent="handleCreate"
      >
        <div class="micro-label">CREATE INVITE LINK</div>

        <div v-if="(plexUsers.length > 0 && plexAuthEnabled) || Boolean(draft.targetPlexId)" class="space-y-1">
          <label class="text-xs font-medium text-fg">
            Target Plex User <span class="text-muted font-normal">(optional)</span>
          </label>
          <select
            v-model="draft.targetPlexId" aria-label="Target Plex user"
            class="field w-full text-base sm:text-sm"
            @change="onTargetPlexChange"
          >
            <option value="">Anyone with the link (open invite)</option>
            <option v-for="pu in plexUsers" :key="pu.external_id" :value="pu.external_id">
              {{ pu.username }}{{ pu.email ? ` (${pu.email})` : '' }}
            </option>
          </select>
          <p v-if="selectedTargetPlexUser" class="text-[11px] text-muted">
            Personal single-use link reserved for Plex user <strong class="text-fg">{{ selectedTargetPlexUser.username }}</strong>. Plex sign-up is required.
          </p>
        </div>

        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <div class="space-y-1">
            <label class="text-xs font-medium text-fg">Label <span class="text-muted font-normal">(optional)</span></label>
            <input
              v-model="draft.label" aria-label="Invite label"
              type="text"
              maxlength="120"
              placeholder="e.g. Family 4K, Weekend Friends"
              class="field w-full text-base sm:text-sm"
            />
          </div>

          <div class="space-y-1">
            <label class="text-xs font-medium text-fg">Requester Role</label>
            <select
              v-if="rolePolicies.length > 1"
              v-model="draft.roleId" aria-label="Invite role"
              class="field w-full text-base sm:text-sm"
            >
              <option v-for="r in rolePolicies" :key="String(r.role_id)" :value="String(r.role_id)">
                {{ r.role_name }}
              </option>
            </select>
            <div v-else class="field w-full text-base sm:text-sm bg-obi text-fg flex items-center">
              {{ selectedRole?.role_name ?? 'Requester' }}
            </div>
          </div>
        </div>

        <div class="grid grid-cols-2 sm:grid-cols-4 gap-2.5">
          <div class="space-y-1">
            <label class="text-[11px] text-muted">Max Uses</label>
            <select
              v-model="draft.max_uses" aria-label="Maximum invite uses"
              class="field w-full text-base sm:text-xs"
              :disabled="Boolean(selectedTargetPlexUser)"
            >
              <option value="1">Single-use (1)</option>
              <option value="5">5 uses</option>
              <option value="10">10 uses</option>
              <option value="">Unlimited</option>
            </select>
          </div>
          <div class="space-y-1">
            <label class="text-[11px] text-muted">Expires In</label>
            <select v-model="draft.expires_in_hours" aria-label="Invite expiration" class="field w-full text-base sm:text-xs">
              <option value="24">24 hours</option>
              <option value="168">7 days</option>
              <option value="720">30 days</option>
              <option value="">Never</option>
            </select>
          </div>
          <div class="col-span-2 flex flex-wrap items-end gap-4 pb-1.5">
            <label
              class="flex items-center gap-2 text-xs"
              :class="plexAuthEnabled && !selectedTargetPlexUser ? 'text-fg cursor-pointer' : 'text-muted cursor-not-allowed'"
              :title="selectedTargetPlexUser ? 'Plex-targeted invites require Plex sign-up' : plexAuthEnabled ? undefined : 'Enable Plex Auth in Settings → Authentication to allow Plex sign-up'"
            >
              <input
                v-model="draft.allow_plex"
                type="checkbox"
                class="h-4 w-4 accent-accent"
                :disabled="!plexAuthEnabled || Boolean(selectedTargetPlexUser)"
              />
              <span>Allow Plex{{ plexAuthEnabled ? '' : ' (Auth disabled)' }}</span>
            </label>
            <label
              class="flex items-center gap-2 text-xs"
              :class="localAuthEnabled && !selectedTargetPlexUser ? 'text-fg cursor-pointer' : 'text-muted cursor-not-allowed'"
              :title="selectedTargetPlexUser ? 'Plex-targeted invites cannot allow local password sign-up' : localAuthEnabled ? undefined : 'Local password auth is disabled in Settings → Authentication'"
            >
              <input
                v-model="draft.allow_local"
                type="checkbox"
                class="h-4 w-4 accent-accent"
                :disabled="!localAuthEnabled || Boolean(selectedTargetPlexUser)"
              />
              <span>Allow Local Password{{ localAuthEnabled ? '' : ' (Auth disabled)' }}</span>
            </label>
          </div>
        </div>

        <div class="space-y-1">
          <label class="text-xs font-medium text-fg">Allowed Request Profiles</label>
          <ProfileGrantsPicker
            mode="user"
            :profiles="profiles"
            :inherited-grants="selectedRole?.profile_grants ?? []"
            :user-overrides="draft.profileOverrides"
            :role-label="selectedRole?.role_name ?? 'Role'"
            @update:user-overrides="draft.profileOverrides = $event"
          />
        </div>

        <div class="space-y-1.5">
          <div class="micro-label">REQUEST LIMITS</div>
          <QuotaLimitEditor
            v-model:movie-limit="draft.movie_limit"
            v-model:movie-window-days="draft.movie_window_days"
            v-model:tv-limit="draft.tv_limit"
            v-model:tv-window-days="draft.tv_window_days"
            :tv-quota-mode="tvQuotaMode"
            :inherit-label="`Uses ${selectedRole?.role_name ?? 'Requester'} / global default`"
          />
        </div>

        <div class="flex flex-wrap items-center justify-between gap-3 pt-1">
          <div class="flex flex-wrap gap-4">
            <label class="flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="draft.plex_auto_request_movies" type="checkbox" class="h-4 w-4 accent-accent" />
              <span>Auto-request Movies</span>
            </label>
            <label class="flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="draft.plex_auto_request_tv" type="checkbox" class="h-4 w-4 accent-accent" />
              <span>Auto-request TV</span>
            </label>
          </div>
        </div>

        <div class="pt-2 border-t border-border space-y-2">
          <label
            class="inline-flex items-center gap-2 text-xs"
            :class="canSendInviteEmail ? 'text-fg cursor-pointer' : 'text-muted cursor-not-allowed'"
            :title="inviteEmailDisabledReason"
          >
            <input
              v-model="draft.send_email"
              type="checkbox"
              class="h-4 w-4 accent-accent"
              :disabled="!canSendInviteEmail"
            />
            <span>Send invitation email</span>
          </label>
          <div v-if="draft.send_email" class="space-y-1">
            <label class="text-[11px] text-muted" for="invite-recipient-email">
              Recipient Email Address
            </label>
            <input
              id="invite-recipient-email"
              v-model="draft.email"
              type="email"
              required
              placeholder="friend@example.com"
              class="field w-full text-base sm:text-sm"
            />
          </div>
          <p v-else-if="inviteEmailDisabledReason" class="text-[11px] text-muted">
            {{ inviteEmailDisabledReason }}
          </p>
        </div>

        <div class="flex flex-wrap items-center justify-end gap-3 pt-1">
          <button type="submit" class="btn btn-primary btn-sm" :disabled="creating">
            <Loader2 v-if="creating" class="h-3.5 w-3.5 animate-spin" />
            <Plus v-else class="h-3.5 w-3.5" />
            <span>{{ draft.send_email ? 'Create & Send Invite' : 'Create & Copy Link' }}</span>
          </button>
        </div>
      </form>

      <!-- Existing Invites List -->
      <div class="space-y-2">
        <div class="micro-label">INVITE LINKS ({{ invites.length }})</div>
        <div v-if="loading" class="py-6 flex items-center justify-center gap-2 text-xs font-mono text-muted">
          <Loader2 class="h-4 w-4 animate-spin" />
          <span>Loading invites…</span>
        </div>
        <div
          v-else-if="invites.length === 0"
          class="rounded-ui border border-dashed border-border bg-bg p-6 text-center text-xs text-muted"
        >
          No invite links yet. Create one above and share it with household members or friends.
        </div>
        <div v-else class="max-h-60 overflow-y-auto divide-y divide-border rounded-ui border border-border bg-bg">
          <div
            v-for="inv in invites"
            :key="String(inv.id)"
            class="p-3 flex flex-col sm:flex-row sm:items-center justify-between gap-2.5"
          >
            <div class="min-w-0 space-y-1">
              <div class="flex flex-wrap items-center gap-1.5">
                <Link2 class="h-3.5 w-3.5 text-accent shrink-0" />
                <span class="text-xs font-semibold text-fg truncate">
                  {{ inv.label || `${inv.role_name} Invite` }}
                </span>
                <span
                  class="rounded-chip border px-1.5 py-0.5 font-mono text-[10px] uppercase"
                  :class="statusPillClass(inv.status)"
                >
                  {{ inv.status.replace('_', ' ') }}
                </span>
                <span class="rounded-chip border border-border bg-card px-1.5 py-0.5 font-mono text-[10px] text-muted">
                  {{ inv.role_name }}
                </span>
                <span
                  v-if="inv.target_plex_id"
                  class="rounded-chip border border-accent/40 bg-accent-soft px-1.5 py-0.5 font-mono text-[10px] text-accent"
                >
                  Plex: {{ inv.target_plex_username || inv.target_plex_id }}
                </span>
              </div>
              <div class="flex flex-wrap items-center gap-2 text-[11px] font-mono text-muted">
                <span>
                  Uses: {{ inv.uses_count }}{{ inv.max_uses != null ? ` / ${inv.max_uses}` : ' (∞)' }}
                </span>
                <span>·</span>
                <span>
                  {{ [inv.allow_plex ? 'Plex' : null, inv.allow_local ? 'Local' : null].filter(Boolean).join(' + ') }}
                </span>
                <template v-if="inv.expires_at">
                  <span>·</span>
                  <span>Expires {{ new Date(inv.expires_at).toLocaleDateString() }}</span>
                </template>
              </div>
            </div>

            <div class="flex items-center gap-1.5 shrink-0">
              <button
                v-if="inv.status === 'active' && inv.code"
                type="button"
                class="btn btn-sm"
                @click="copyInvite(inv)"
              >
                <Check v-if="copiedId === String(inv.id)" class="h-3.5 w-3.5 text-ok" />
                <Copy v-else class="h-3.5 w-3.5" />
                <span>{{ copiedId === String(inv.id) ? 'Copied' : 'Copy Link' }}</span>
              </button>
              <button
                v-if="inv.status === 'active' && canWriteInvites && (Boolean(inv.code) || isActorAdmin)"
                type="button"
                class="btn btn-sm text-err hover:border-err/60"
                :disabled="revokingId === String(inv.id)"
                @click="handleRevoke(String(inv.id))"
              >
                <Loader2 v-if="revokingId === String(inv.id)" class="h-3.5 w-3.5 animate-spin" />
                <Trash2 v-else class="h-3.5 w-3.5" />
                <span>Revoke</span>
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>

    <template #footer>
      <div class="flex justify-end">
        <button type="button" class="btn" @click="emit('close')">Close</button>
      </div>
    </template>
  </ArchitecturalModal>
</template>
